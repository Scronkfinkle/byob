//! Wakes: a companion works on its own, in an unattended turn not tied to a routine ("Check
//! in now", its morning check-in, a plugin's trigger, a hand-off from another companion).
//!
//! - **Where.** A new work chat under it (titled `Wren · Check-in · Fri 8:00 AM`,
//!   [`WakeChat`]). The turn has its persona, its unattended policy,
//!   a note that nobody is watching ([`super::persona::unattended_note`]), and `report`,
//!   `text_me` and `update_goal` besides what the caller adds.
//! - **How many.** One wake per companion at a time and at most [`MAX_WAKES_RUNNING`] working
//!   over all companions (apart from routines' runs, so neither starves the other; one waiting
//!   for the user doesn't count); the others wait in order, at most [`MAX_QUEUED`] per
//!   companion. A wake whose chat is busy waits too.
//! - **Budget.** At most `budget.wakes_per_day` in any 24 hours: beyond it a wake is skipped
//!   and noted in its activity. A wake that works longer than `budget.run_minutes` (time
//!   waiting for an approval left out) is stopped and ends "ran too long". An approval of a
//!   wake nobody answers is denied after 12 hours ([`NOBODY_ANSWERED`]).
//! - **Chats.** Work chats beyond the latest [`KEEP_WORK_CHATS`] are deleted (pinned ones and
//!   the home chat never are).

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use byob_protocol::companions::ActivityItem;
use byob_types::companion::words;
use byob_types::routine::Report;
use serde_json::json;

use super::{Attendance, cut, persona};
use crate::Engine;

/// Most wakes going at once, over all companions.
pub const MAX_WAKES_RUNNING: usize = 2;
/// Most wakes waiting per companion.
pub const MAX_QUEUED: usize = 20;
/// Work chats kept per companion (pinned ones aside).
pub const KEEP_WORK_CHATS: usize = 30;
/// How long an approval of a wake waits for the user.
pub const APPROVAL_TIMEOUT_MS: i64 = crate::routines::APPROVAL_TIMEOUT_MS;
/// The window `wakes_per_day` counts in.
const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Why a wake stopped by its time budget failed.
pub const RAN_TOO_LONG: &str = "it was still working past its time budget, so byob stopped it";
/// What the model is told when nobody answered its approval card in time.
pub const NOBODY_ANSWERED: &str = "nobody answered within 12 hours (you were working on your own), so it didn't run. Don't try it again now: carry on without it, and if the user needs to do it themselves, say so with report.";

/// What woke a companion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WakeCause {
    /// "Check in now", with what the user asked (empty: a check-in).
    Manual { text: String },
    /// Its schedule (the check-in, or a watch `routine`).
    Schedule { routine: Option<String> },
    /// A plugin's trigger fired a watch.
    Trigger { routine: String, plugin: String, trigger: String },
    /// Another companion handed it a task from `origin_chat`.
    HandOff { from: String, origin_chat: String, depth: u8 },
    /// Time to turn feedback into notes.
    Reflect,
    /// A message reached it (a phone text, a room): not a wake of its own.
    Message,
    /// Its own work between the user's messages: agenda item `item`, or planning (`None`).
    Work { item: Option<String> },
}

impl WakeCause {
    /// One word, for activity and plugins.
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Self::Manual { .. } => "manual",
            Self::Schedule { .. } => "schedule",
            Self::Trigger { .. } => "trigger",
            Self::HandOff { .. } => "handoff",
            Self::Reflect => "reflect",
            Self::Message => "message",
            Self::Work { .. } => "work",
        }
    }

    /// Its own work (not a check-in, watch, hand-off or reflection).
    pub(crate) fn is_work(&self) -> bool {
        matches!(self, Self::Work { .. })
    }

    /// Why it woke, for the note (`because …`).
    pub(crate) fn why(&self) -> String {
        match self {
            Self::Manual { text } if text.is_empty() => "the user pressed Check in now".into(),
            Self::Manual { .. } => "the user asked you something with Check in now".into(),
            Self::Schedule { routine: None } => "it's time for your check-in".into(),
            Self::Schedule { routine: Some(r) } => format!("your watch \"{r}\" is due"),
            Self::Trigger { plugin, trigger, .. } => format!("the plugin {plugin}'s trigger \"{trigger}\" fired"),
            Self::HandOff { from, .. } => format!("{from} handed you a task"),
            Self::Reflect => "it's time to look back at the user's feedback".into(),
            Self::Message => "a message reached you".into(),
            Self::Work { .. } => "you have time for work of your own".into(),
        }
    }

    /// The work chat's title part (`Check-in`).
    fn title(&self) -> &'static str {
        match self {
            Self::Manual { text } if text.is_empty() => "Check-in",
            Self::Manual { .. } => "Asked",
            Self::Schedule { routine: None } => "Check-in",
            Self::Schedule { .. } | Self::Trigger { .. } => "Watch",
            Self::HandOff { .. } => "Hand-off",
            Self::Reflect => "Reflection",
            Self::Message => "Message",
            Self::Work { .. } => "Work",
        }
    }
}

/// Where a wake works.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WakeChat {
    /// A new work chat under the companion.
    NewRun,
}

/// A wake to start.
pub(crate) struct Wake {
    pub(crate) cause: WakeCause,
    /// The message it starts with (shown in the chat).
    pub(crate) text: String,
    pub(crate) chat: WakeChat,
    /// The routine whose run this is, if any (its grants count too).
    pub(crate) routine: Option<String>,
    /// Tools the caller adds for this wake.
    pub(crate) tools: Vec<Arc<dyn byob_tools::Tool>>,
    /// Rules it works within besides its companion's (a hand-off: the handing one's).
    pub(crate) cap: Option<crate::permissions::Policy>,
    /// What the model is told before the message instead of the usual note.
    pub(crate) note: Option<String>,
    /// How its turn runs besides (its own work: see [`crate::RunSetup`]).
    pub(crate) only_tools: Option<Vec<String>>,
    pub(crate) max_calls: Option<usize>,
    pub(crate) hidden: bool,
    pub(crate) budget_note: Option<String>,
}

impl Wake {
    /// A wake for `cause` in `chat`, with the message the cause makes.
    pub(crate) fn new(cause: WakeCause, chat: WakeChat) -> Self {
        let text = match &cause {
            WakeCause::Manual { text } if !text.trim().is_empty() => text.trim().to_owned(),
            WakeCause::Reflect => "Look back at the feedback since your last reflection and keep what you learn in your memory.".to_owned(),
            _ => "Check in: look at your goals and watches, see whether anything needs doing or telling, and do it.".to_owned(),
        };
        Self { cause, text, chat, routine: None, tools: Vec::new(), cap: None, note: None, only_tools: None, max_calls: None, hidden: false, budget_note: None }
    }
}

/// A started wake.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WakeTicket {
    /// Its chat (empty while it waits for a free slot).
    pub(crate) chat: String,
    /// Its reply entry (0 while it waits).
    pub(crate) entry: u64,
    pub(crate) wake: u64,
}

/// How a companion's turn ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WakeStatus {
    Reported,
    Quiet,
    Failed(String),
    Stopped,
    TooLong,
    Skipped(String),
}

impl WakeStatus {
    pub(crate) fn word(&self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Quiet => "quiet",
            Self::Failed(_) => "failed",
            Self::Stopped => "stopped",
            Self::TooLong => "too_long",
            Self::Skipped(_) => "skipped",
        }
    }

    pub(crate) fn label(&self) -> &'static str {
        match self {
            Self::Reported => "reported",
            Self::Quiet => "nothing new",
            Self::Failed(_) => "failed",
            Self::Stopped => "stopped",
            Self::TooLong => "ran too long",
            Self::Skipped(_) => "skipped",
        }
    }
}

/// What a companion's turn came to (for the heartbeat, rooms and learning).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WakeOutcome {
    pub(crate) companion: String,
    pub(crate) chat: String,
    pub(crate) entry: u64,
    /// The wake it was (`None`: a turn the user started, or a watch's run).
    pub(crate) wake: Option<u64>,
    pub(crate) cause: WakeCause,
    pub(crate) status: WakeStatus,
    /// Its answer, at most 3000 characters.
    pub(crate) answer: String,
    pub(crate) report: Option<Report>,
}

/// A wake waiting for a slot.
struct Queued {
    id: u64,
    companion: String,
    wake: Wake,
}

/// A wake going now.
#[derive(Debug, Clone)]
pub(crate) struct Active {
    pub(crate) companion: String,
    pub(crate) chat: String,
    pub(crate) cause: WakeCause,
    /// When it started, how long it waited for the user in all, and since when it waits now
    /// (ms): what counts toward its `run_minutes`.
    started: i64,
    waited: i64,
    waiting_since: Option<i64>,
    waiting: usize,
    pub(crate) too_long: bool,
}

impl Active {
    fn worked(&self, now: i64) -> i64 {
        let waiting = self.waiting_since.map_or(0, |since| now.saturating_sub(since));
        now.saturating_sub(self.started).saturating_sub(self.waited).saturating_sub(waiting)
    }
}

/// The wake pool: waiting, going, and when each companion woke in the last day.
#[derive(Default)]
pub(crate) struct Wakes {
    next: u64,
    queue: VecDeque<Queued>,
    /// By reply entry.
    active: BTreeMap<u64, Active>,
    starts: BTreeMap<String, VecDeque<i64>>,
}

impl Wakes {
    pub(crate) fn restore_starts(&mut self, id: &str, mut starts: Vec<i64>) {
        starts.sort_unstable();
        self.starts.insert(id.to_owned(), starts.into());
    }

    /// Wakes of companion `id` in the 24 hours before `now`.
    pub(crate) fn today(&self, id: &str, now: i64) -> u32 {
        let n = self.starts.get(id).map_or(0, |s| s.iter().filter(|t| now.saturating_sub(**t) < DAY_MS).count());
        u32::try_from(n).unwrap_or(u32::MAX)
    }

    fn started(&mut self, id: &str, now: i64) {
        let s = self.starts.entry(id.to_owned()).or_default();
        s.push_back(now);
        while s.front().is_some_and(|t| now.saturating_sub(*t) >= DAY_MS) {
            s.pop_front();
        }
    }

    /// Wakes going now that work (not waiting for the user): what takes a slot.
    pub(crate) fn working(&self) -> usize {
        self.active.values().filter(|a| a.waiting == 0).count()
    }

    pub(crate) fn running(&self, id: &str) -> bool {
        self.active.values().any(|a| a.companion == id)
    }

    /// Some wake waits for a slot.
    pub(crate) fn waiting_any(&self) -> bool {
        !self.queue.is_empty()
    }

    /// The companion whose own work turn `entry` is.
    pub(crate) fn work_of(&self, entry: u64) -> Option<String> {
        self.active.get(&entry).filter(|a| a.cause.is_work()).map(|a| a.companion.clone())
    }

    /// Drop companion `id`'s waiting work (work never waits in the queue).
    pub(crate) fn forget_work(&mut self, id: &str) {
        self.queue.retain(|q| q.companion != id || !q.wake.cause.is_work());
    }

    pub(crate) fn queued(&self, id: &str) -> usize {
        self.queue.iter().filter(|q| q.companion == id).count()
    }

    /// Whether turn `entry` is a wake doing a task another companion handed it.
    pub(crate) fn handed_off(&self, entry: u64) -> bool {
        self.active.get(&entry).is_some_and(|a| matches!(a.cause, WakeCause::HandOff { .. }))
    }

    /// Wake `wid` waits for a slot still.
    pub(crate) fn is_queued(&self, wid: u64) -> bool {
        self.queue.iter().any(|q| q.id == wid)
    }

    /// The chats companion `id`'s wakes work in now.
    pub(crate) fn chats_of(&self, id: &str) -> Vec<String> {
        self.active.values().filter(|a| a.companion == id).map(|a| a.chat.clone()).collect()
    }

    /// Drop companion `id`'s waiting wakes.
    pub(crate) fn forget(&mut self, id: &str) {
        self.queue.retain(|q| q.companion != id);
    }

    pub(crate) fn waiting(&mut self, entry: u64, now: i64) {
        if let Some(a) = self.active.get_mut(&entry) {
            a.waiting = a.waiting.saturating_add(1);
            a.waiting_since.get_or_insert(now);
        }
    }

    pub(crate) fn answered(&mut self, entry: u64, now: i64) {
        if let Some(a) = self.active.get_mut(&entry) {
            a.waiting = a.waiting.saturating_sub(1);
            if a.waiting == 0
                && let Some(since) = a.waiting_since.take()
            {
                a.waited = a.waited.saturating_add(now.saturating_sub(since));
            }
        }
    }

    pub(crate) fn finish(&mut self, entry: u64) -> Option<Active> {
        self.active.remove(&entry)
    }

    /// The wake of turn `entry` was stopped by its time budget.
    pub(crate) fn too_long(&self, entry: u64) -> bool {
        self.active.get(&entry).is_some_and(|a| a.too_long)
    }
}

/// Whether activity line `v` is a wake that counts toward `wakes_per_day` (rebuilding the
/// count after a restart): a "woke" line, but not one of its own work's runs (earlier builds
/// noted those as woke too).
pub(crate) fn counts_as_wake(v: &serde_json::Value) -> bool {
    let work = WakeCause::Work { item: None }.why();
    v["kind"] == "woke" && !v["title"].as_str().is_some_and(|t| t.ends_with(&work))
}

/// A work chat's title: `Wren · Check-in · Fri 8:00 AM`.
fn run_title(name: &str, cause: &WakeCause, zone: Option<&str>, now: i64) -> String {
    let t = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now).unwrap_or_default();
    let local = byob_when::time::UserZone::detect(zone).local(t);
    format!("{} · {} · {}", cut(name, 40), cause.title(), local.format("%a %-I:%M %p"))
}

impl Engine {
    /// Wake companion `id`: an unattended turn now, or as soon as a slot is free (the ticket
    /// then has no chat yet). Refused while it's paused (but a message still reaches it),
    /// and skipped (noted in its activity) once it used its wakes for the day.
    pub(crate) fn wake_companion(&mut self, id: &str, wake: Wake) -> Result<super::wake::WakeTicket, String> {
        let c = self.companion(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        if !c.awake && wake.cause != WakeCause::Message {
            return Err(format!("{} is paused; wake it up first", c.name));
        }
        let now = self.now_ms();
        let work = wake.cause.is_work();
        if !work {
            // Check-ins, watches and hand-offs come before its own work.
            super::work::make_room(self, id);
        }
        // Its own work has a budget of its own (see `work`), apart from `wakes_per_day`.
        let budget = if work { Ok(()) } else { self.within_budget(id, now) };
        if let Err(why) = budget {
            self.activity(
                id,
                ActivityItem {
                    at: now,
                    kind: "skipped".into(),
                    title: format!("Skipped a {}", wake.cause.title().to_lowercase()),
                    body: why.clone(),
                    status: Some("skipped".into()),
                    ..ActivityItem::default()
                },
            );
            return Err(why);
        }
        self.companions.wakes.next = self.companions.wakes.next.saturating_add(1);
        let wid = self.companions.wakes.next;
        if self.can_start(id, &wake) {
            return self.start_wake(id, wid, wake);
        }
        if self.companions.wakes.queued(id) >= MAX_QUEUED {
            return Err(format!("{} has {MAX_QUEUED} wakes waiting already", c.name));
        }
        self.companions.wakes.queue.push_back(Queued { id: wid, companion: id.to_owned(), wake });
        self.broadcast_companions();
        Ok(WakeTicket { chat: String::new(), entry: 0, wake: wid })
    }

    /// Companion `id` may wake again (its `wakes_per_day`).
    fn within_budget(&self, id: &str, now: i64) -> Result<(), String> {
        let Some(c) = self.companion(id) else { return Err(format!("there's no {} {id:?}", words::ONE)) };
        let today = self.companions.wakes.today(id, now);
        if today >= c.budget.wakes_per_day {
            return Err(format!("{} already woke {today} times in the last day (its budget is {})", c.name, c.budget.wakes_per_day));
        }
        Ok(())
    }

    /// A slot is free for companion `id`'s `wake`.
    fn can_start(&self, id: &str, wake: &Wake) -> bool {
        if self.companions.wakes.running(id) || self.companions.wakes.working() >= MAX_WAKES_RUNNING {
            return false;
        }
        match &wake.chat {
            WakeChat::NewRun => true,
        }
    }

    /// Start wake `wid` of companion `id` now.
    fn start_wake(&mut self, id: &str, wid: u64, wake: Wake) -> Result<WakeTicket, String> {
        let c = self.companion(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        let now = self.now_ms();
        let zone = c.quiet.as_ref().and_then(|q| q.zone.clone());
        let chat = match &wake.chat {
            WakeChat::NewRun => self.new_companion_chat(id, &run_title(&c.name, &wake.cause, zone.as_deref(), now)),
        };
        let chat = match chat {
            Ok(c) => c,
            Err(e) => return Err(self.wake_failed(id, &wake.cause, e)),
        };
        let eff = self.chat_settings(Some(&chat), None).effective;
        // Its own work tells the user only with `tell_user` (after a second look).
        let mut tools: Vec<Arc<dyn byob_tools::Tool>> = if wake.cause.is_work() {
            Vec::new()
        } else {
            vec![Arc::new(crate::routine_tools::ReportTool { inbox: self.inbox.clone() }), Arc::new(crate::messaging::TextMeTool { inbox: self.inbox.clone() })]
        };
        tools.extend(wake.tools);
        // A run of one of its routines: within the companion and within that routine (a watch
        // saved read only stays read only, however much the companion may do).
        let mut policy = self.companion_policy(&c, Attendance::Unattended, &eff);
        if let Some(r) = wake.routine.as_deref().and_then(|r| self.routines.list.get(r)) {
            policy = policy.tighter(crate::routines::run_policy(r.allowed));
        }
        if let Some(cap) = wake.cap {
            policy = policy.tighter(cap);
        }
        let setup = crate::RunSetup {
            routine: wake.routine.clone(),
            actor: Some(id.to_owned()),
            wake: Some(wid),
            note: wake.note.clone().unwrap_or_else(|| persona::unattended_note(&c, &wake.cause, zone.as_deref(), now)),
            policy,
            tools,
            only_tools: wake.only_tools.clone(),
            max_calls: wake.max_calls,
            hidden: wake.hidden,
            budget_note: wake.budget_note.clone(),
        };
        let entry = match self.begin_turn_with(&chat, wake.text.clone(), Vec::new(), Some(setup)) {
            Ok(e) => e,
            Err(e) => return Err(self.wake_failed(id, &wake.cause, e)),
        };
        self.companions.wakes.active.insert(
            entry,
            Active {
                companion: id.to_owned(),
                chat: chat.clone(),
                cause: wake.cause.clone(),
                started: now,
                waited: 0,
                waiting_since: None,
                waiting: 0,
                too_long: false,
            },
        );
        self.companions.last_active.insert(id.to_owned(), now);
        // A run of one of its routines (its check-in, a watch): the routine's run from here.
        self.routine_wake_started(wake.routine.as_deref(), &chat);
        // Its own work has a budget of its own and notes its runs itself (see `work`): only
        // other wakes are "woke" lines, which a restart counts toward `wakes_per_day` again.
        if !wake.cause.is_work() {
            self.companions.wakes.started(id, now);
            self.activity(
                id,
                ActivityItem {
                    at: now,
                    kind: "woke".into(),
                    title: format!("{} woke: {}", c.name, wake.cause.why()),
                    chat: Some(chat.clone()),
                    ..ActivityItem::default()
                },
            );
        }
        self.emit(&chat, "companion_woke", json!({"companion": id, "cause": wake.cause.word()}));
        self.broadcast_companions();
        Ok(WakeTicket { chat, entry, wake: wid })
    }

    /// A wake that couldn't start: noted, and why.
    fn wake_failed(&mut self, id: &str, cause: &WakeCause, why: String) -> String {
        log::warn!("companion {id}: a wake couldn't start: {why}");
        let at = self.now_ms();
        self.activity(
            id,
            ActivityItem {
                at,
                kind: "failed".into(),
                title: format!("A {} couldn't start", cause.title().to_lowercase()),
                body: why.clone(),
                status: Some("failed".into()),
                ..ActivityItem::default()
            },
        );
        why
    }

    /// Start waiting wakes while slots are free, in order (one whose companion is paused,
    /// gone or over its budget is dropped).
    pub(crate) fn start_queued_wakes(&mut self) {
        let mut i = 0;
        while i < self.companions.wakes.queue.len() {
            if self.companions.wakes.working() >= MAX_WAKES_RUNNING {
                return;
            }
            let Some(q) = self.companions.wakes.queue.get(i) else { return };
            let gone = self.companion(&q.companion).is_none_or(|c| !c.awake && q.wake.cause != WakeCause::Message);
            if gone {
                self.companions.wakes.queue.remove(i);
                continue;
            }
            if !self.can_start(&q.companion, &q.wake) {
                i += 1;
                continue;
            }
            let Some(q) = self.companions.wakes.queue.remove(i) else { return };
            let now = self.now_ms();
            let budget = if q.wake.cause.is_work() { Ok(()) } else { self.within_budget(&q.companion, now) };
            if let Err(why) = budget {
                self.activity(
                    &q.companion,
                    ActivityItem {
                        at: now,
                        kind: "skipped".into(),
                        title: "Skipped a wake".into(),
                        body: why,
                        status: Some("skipped".into()),
                        ..ActivityItem::default()
                    },
                );
                continue;
            }
            let _ = self.start_wake(&q.companion, q.id, q.wake);
        }
    }

    /// Deny approvals of wakes nobody answered in 12 hours (watches' runs are the routines').
    pub(crate) fn expire_companion_waits(&mut self, now: i64) {
        if self.pending.is_empty() {
            return;
        }
        let expired = |p: &crate::Pending, run: Option<&crate::Running>| {
            run.is_some_and(|r| r.routine.is_none() && r.actor.as_ref().is_some_and(super::ActorTurn::unattended))
                && now.saturating_sub(p.asked_at) >= APPROVAL_TIMEOUT_MS
        };
        let entries: Vec<u64> = self.pending.values().filter(|p| expired(p, self.turns.get(&p.entry))).map(|p| p.entry).collect();
        if entries.is_empty() {
            return;
        }
        self.deny_pending(expired, NOBODY_ANSWERED);
        for e in entries {
            self.companion_answered(e);
        }
    }

    /// Stop wakes that worked longer than their companion's `run_minutes`.
    pub(crate) fn stop_long_wakes(&mut self, now: i64) {
        let over: Vec<(u64, String, String)> = self
            .companions
            .wakes
            .active
            .iter()
            .filter(|(_, a)| !a.too_long)
            .filter(|(_, a)| {
                let limit = self.companion(&a.companion).map_or(i64::from(byob_types::companion::DEFAULT_RUN_MINUTES), |c| i64::from(c.budget.run_minutes));
                a.worked(now) >= limit.saturating_mul(60_000)
            })
            .map(|(e, a)| (*e, a.chat.clone(), a.companion.clone()))
            .collect();
        for (entry, chat, id) in over {
            if let Some(a) = self.companions.wakes.active.get_mut(&entry) {
                a.too_long = true;
            }
            log::warn!("companion {id}: its wake went past its time budget; stopping it");
            self.stop_chat(&chat);
        }
    }
}

/// Delete companion `id`'s work chats beyond the latest [`KEEP_WORK_CHATS`] (its home chat,
/// pinned and busy chats stay).
pub(crate) fn prune_work_chats(e: &mut Engine, id: &str) {
    let home = e.companion(id).and_then(|c| c.home.clone());
    let mut work: Vec<byob_store::Chat> = e.companion_chats(id).into_iter().filter(|c| Some(&c.id) != home.as_ref() && c.pinned_at.is_none()).collect();
    work.sort_by(|a, b| (b.updated_at, &b.id).cmp(&(a.updated_at, &a.id)));
    let gone: Vec<String> = work.into_iter().skip(KEEP_WORK_CHATS).map(|c| c.id).filter(|c| !e.chat_busy(c)).collect();
    if gone.is_empty() {
        return;
    }
    for chat in &gone {
        if let Err(err) = e.remove_chat(chat) {
            log::warn!("companion {id}: couldn't delete an old work chat: {err}");
        }
    }
    e.refresh_folder_stats();
    e.broadcast_workspaces();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_day_budget_counts_the_last_24_hours() {
        let mut w = Wakes::default();
        w.started("wren", 0);
        w.started("wren", 1000);
        assert_eq!(w.today("wren", 2000), 2);
        assert_eq!(w.today("wren", DAY_MS + 500), 1, "the first is more than a day old");
        assert_eq!(w.today("robin", 0), 0);
    }

    #[test]
    fn its_own_work_doesnt_count_as_a_wake_after_a_restart() {
        let line = |kind: &str, why: String| json!({"kind": kind, "title": format!("Wren woke: {why}"), "at": 1});
        assert!(counts_as_wake(&line("woke", WakeCause::Manual { text: String::new() }.why())));
        assert!(counts_as_wake(&line("woke", WakeCause::Schedule { routine: None }.why())));
        assert!(!counts_as_wake(&line("woke", WakeCause::Work { item: Some("a1".into()) }.why())), "an earlier build's line of its own work");
        assert!(!counts_as_wake(&line("working", WakeCause::Manual { text: String::new() }.why())));
    }

    #[test]
    fn waiting_doesnt_count_as_work() {
        let mut a = Active {
            companion: "w".into(),
            chat: "c".into(),
            cause: WakeCause::Reflect,
            started: 0,
            waited: 0,
            waiting_since: None,
            waiting: 0,
            too_long: false,
        };
        let mut w = Wakes::default();
        w.active.insert(7, a.clone());
        w.waiting(7, 1000);
        w.answered(7, 61_000);
        a = w.active.get(&7).cloned().unwrap();
        assert_eq!(a.worked(70_000), 10_000);
        assert!(run_title("Wren", &WakeCause::Manual { text: String::new() }, Some("UTC"), 0).starts_with("Wren · Check-in · Thu 12:00 AM"));
    }
}
