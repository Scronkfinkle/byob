//! Companions: named helpers that live in byob and keep working toward goals the user gives
//! them while byob runs (see [`byob_types::companion`]). This module is the engine's core of
//! them: what safety and state ownership need, whatever plugin is on.
//!
//! - **The registry.** `<config>/companions.json` ([`byob_store::Companions`]), synced to
//!   clients with the cap `companions` ([`ServerMsg::Companions`], after the Welcome and on
//!   any change). Saving a new companion makes its computer (a project at
//!   `<data>/companions/<id>/files`, `extra.companion` = its id, in a container when Docker or
//!   Podman is there) and its home chat (origin `companion:<id>`).
//! - **Actor-bound turns.** Every turn in a companion's chat carries that companion
//!   ([`ActorTurn`]): its persona goes into the system prompt ([`persona`]), its messages carry
//!   it ([`byob_protocol::Entry::actor`]), backend events and requests carry `actor`. A turn
//!   the user started (typed, or from the phone) is [`Attendance::Attended`] and runs under the
//!   companion's `attended` approvals or the chat's; one it does on its own (a wake, a watch, a
//!   hand-off) is [`Attendance::Unattended`] and runs under `run_policy(unattended)`: what it
//!   may do runs, everything else waits for the user (never refused, never Never ask).
//!   "Always" there grants the tool to this companion only ([`Engine::grant_companion`]).
//! - **Wakes** ([`wake`]): an unattended turn not tied to a routine, with its own pool, queue,
//!   budget and time limit.
//! - **Posted updates** ([`Engine::post_update`]): a message from a companion appended to a
//!   chat without a turn (digests, hand-off results).
//! - **Activity** (`<data>/companions/<id>/activity.jsonl`, the last 500) and
//!   [`ServerMsg::CompanionEvent`]s; what it posted for the user (digests, findings,
//!   questions) also goes to `found.jsonl` ([`ServerMsg::CompanionFound`]).
//!
//! The face (tools, the persona's prompt part binding, guidance) is the bundled `companions`
//! plugin; switching it off hides the feature but loosens nothing. Later parts plug in at
//! [`schedule`] (heartbeat, watches), [`learn`] (feedback), [`rooms`] and [`work`] (its own
//! work between your messages).

pub(crate) mod learn;
pub(crate) mod persona;
pub(crate) mod rooms;
pub(crate) mod schedule;
pub(crate) mod tools;
pub(crate) mod wake;
pub(crate) mod work;

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use byob_protocol::companions::{ActivityItem, CAP_COMPANIONS, CompanionEventKind, CompanionState, CompanionStatus, CompanionView, RoomView};
use byob_protocol::{ClientMsg, ServerMsg, ToolAccess};
use byob_store::{JsonlLog, NewMessage, Paths};
use byob_types::companion::{self, Companion, GoalStatus, MAX_COMPANIONS, words};
use byob_types::config::{Approvals, Effective, EnvKind, Layer};
use byob_types::origin::{self, Origin};
use byob_types::routine::Report;
use serde_json::{Value, json};

use crate::permissions::{Policy, Rule};
use crate::routines::run_policy;
use crate::{ClientId, Engine};

pub(crate) use wake::{Wake, WakeCause, WakeChat, WakeOutcome, WakeStatus};

/// Lines kept in a companion's activity log.
pub const ACTIVITY_LINES: usize = 500;
/// Lines kept of what a companion posted for the user (`found.jsonl`), apart from its
/// activity so a busy day of its own work doesn't push its findings out.
pub const FOUND_LINES: usize = 100;
/// Longest body kept with a found item (characters; the whole message is in its chat).
pub const MAX_FOUND_BODY: usize = 1200;
/// The workspace field that makes a project a companion's computer.
pub const COMPUTER_FIELD: &str = "companion";
/// Longest answer kept in a [`WakeOutcome`] (characters).
pub const MAX_OUTCOME_ANSWER: usize = 3000;

/// Whether the user is there for a turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Attendance {
    /// The user started it (typed it, in the window or from the phone).
    Attended,
    /// The companion works on its own (a wake, a watch, a trigger, a hand-off, reflection).
    Unattended,
}

/// The companion a running turn belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ActorTurn {
    pub(crate) companion: String,
    pub(crate) attendance: Attendance,
    /// The wake this turn is ([`wake`]), if it is one.
    pub(crate) wake: Option<u64>,
}

impl ActorTurn {
    pub(crate) fn unattended(&self) -> bool {
        self.attendance == Attendance::Unattended
    }
}

/// A message from a companion appended to a chat without a turn ([`Engine::post_update`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Update {
    /// The companion it's from.
    pub(crate) actor: Option<String>,
    /// `digest`, `handoff`, … (open).
    pub(crate) kind: String,
    pub(crate) title: String,
    pub(crate) body: String,
    /// The chat it came from (a work chat), linked under it.
    pub(crate) link: Option<String>,
}

/// What a companion tool asks of the engine (see [`tools`]).
pub(crate) enum Op {
    Create {
        companion: Box<Companion>,
    },
    Update {
        id: String,
        apply: Box<dyn FnOnce(Companion) -> Result<Companion, String> + Send>,
    },
    Delete {
        id: String,
    },
    List,
    /// The companion whose turn runs in the asking chat changes one of its goals.
    UpdateGoal {
        goal: String,
        status: Option<GoalStatus>,
        progress: Option<String>,
    },
    /// The companion whose turn runs in the asking chat hands `task` to companion `to`.
    HandOff {
        to: String,
        task: String,
        report_back: bool,
    },
    /// The companion whose turn runs in the asking chat changes its agenda.
    Agenda(Box<work::AgendaOp>),
    /// Its own work may still tell the user something this run (before the second look).
    MayTell,
    /// Its own work tells the user something (after the second look's `verdict`).
    Tell {
        kind: String,
        title: String,
        body: String,
        verdict: work::Verdict,
    },
}

/// Companions, their logs, wakes and what their turns reported.
pub(crate) struct Companions {
    pub(crate) list: byob_store::Companions,
    /// `<data>/companions` (`None`: everything in memory).
    data: Option<PathBuf>,
    /// Where computers' folders go when there's no data folder (tests, throwaway runs).
    scratch: PathBuf,
    pub(crate) logs: BTreeMap<String, JsonlLog>,
    /// What each posted for the user (`found.jsonl`).
    pub(crate) found: BTreeMap<String, JsonlLog>,
    pub(crate) wakes: wake::Wakes,
    /// What the turn in a chat reported (`report`), by chat.
    pub(crate) reports: BTreeMap<String, Report>,
    /// When each last worked (ms).
    pub(crate) last_active: BTreeMap<String, i64>,
    /// Their feedback and reflections ([`learn`]).
    pub(crate) learning: learn::Learning,
    /// Who speaks next in rooms, open hand-offs ([`rooms`]).
    pub(crate) rooms: rooms::Rooms,
    /// Those in their quiet hours at the last tick (clients hear when that changes).
    pub(crate) quiet: std::collections::BTreeSet<String>,
    /// Their own work: agendas, runs, budgets ([`work`]).
    pub(crate) work: work::Work,
    /// The questions each asked the user that may still be open (from `found.jsonl`).
    questions: BTreeMap<String, Vec<Question>>,
    /// Companions deleted with everything of them while a run of theirs was still stopping:
    /// what's left of them goes once it has (`<data>/companions/leaving.json`, so a restart
    /// finishes it).
    pub(crate) leaving: Vec<Leaving>,
}

/// A question a companion posted for the user ([`Companions::questions`]).
#[derive(Debug, Clone, PartialEq, Eq)]
struct Question {
    at: i64,
    chat: Option<String>,
    entry: Option<u64>,
}

/// Most questions kept per companion as may be open ([`Companions::questions`]).
const OPEN_QUESTIONS_KEPT: usize = 20;

/// Of `list`, only the questions that may still be open at `now` stay (the newest
/// [`OPEN_QUESTIONS_KEPT`] of the last [`byob_protocol::companions::QUESTION_OPEN_MS`]): a
/// companion that asks a lot doesn't grow it while byob runs.
fn keep_open(list: &mut Vec<Question>, now: i64) {
    list.retain(|q| now.saturating_sub(q.at) < byob_protocol::companions::QUESTION_OPEN_MS);
    let over = list.len().saturating_sub(OPEN_QUESTIONS_KEPT);
    list.drain(..over);
}

/// A companion deleted with everything of it, whose chats were still busy.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Leaving {
    id: String,
    /// Its computer (a project), to go with it unless a chat of yours works there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    project: Option<String>,
}

impl Companions {
    pub(crate) fn open(paths: Option<&Paths>) -> Self {
        let list = byob_store::Companions::load(paths.map(|p| p.config_dir.as_path()));
        let data = paths.map(|p| p.data_dir.join("companions"));
        let scratch = std::env::temp_dir().join(format!("byob-companions-{}", std::process::id()));
        let mut c = Self {
            list,
            data,
            scratch,
            logs: BTreeMap::new(),
            found: BTreeMap::new(),
            wakes: wake::Wakes::default(),
            reports: BTreeMap::new(),
            last_active: BTreeMap::new(),
            learning: learn::Learning::default(),
            rooms: rooms::Rooms::default(),
            quiet: std::collections::BTreeSet::new(),
            work: work::Work::default(),
            questions: BTreeMap::new(),
            leaving: Vec::new(),
        };
        c.leaving = c.leaving_path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
        // Wakes in the last day count toward the budget after a restart too.
        let ids: Vec<String> = c.list.companions.iter().map(|x| x.id.clone()).collect();
        for id in ids {
            // (Its own work's runs have a budget of their own.)
            let starts: Vec<i64> =
                c.log(&id).read_last(ACTIVITY_LINES, None).iter().filter(|v| wake::counts_as_wake(v)).filter_map(|v| v["at"].as_i64()).collect();
            c.wakes.restore_starts(&id, starts);
            let work = c.data.as_ref().filter(|_| companion::id_ok(&id)).map(|d| d.join(&id).join("work.json"));
            c.work.load(&id, work);
            c.read_questions(&id);
        }
        c
    }

    /// Where the companions deleted while their run stopped are kept.
    fn leaving_path(&self) -> Option<PathBuf> {
        self.data.as_ref().map(|d| d.join("leaving.json"))
    }

    fn save_leaving(&self) {
        let Some(path) = self.leaving_path() else { return };
        let saved = if self.leaving.is_empty() {
            std::fs::remove_file(&path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        } else {
            let text = serde_json::to_string_pretty(&self.leaving).unwrap_or_default();
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, text))
        };
        if let Err(e) = saved {
            log::warn!("couldn't save {}: {e}", path.display());
        }
    }

    /// Read again which questions companion `id` asked that may still be open.
    fn read_questions(&mut self, id: &str) {
        let items: Vec<Question> = self
            .found_log(id)
            .read_last(FOUND_LINES, None)
            .iter()
            .filter(|v| v["kind"] == "question" && !matches!(v["status"].as_str(), Some("dismissed" | "answered")))
            .filter_map(|v| Some(Question { at: v["at"].as_i64()?, chat: v["chat"].as_str().map(str::to_owned), entry: v["entry"].as_u64() }))
            .collect();
        if items.is_empty() {
            self.questions.remove(id);
        } else {
            self.questions.insert(id.to_owned(), items);
        }
    }

    pub(crate) fn get(&self, id: &str) -> Option<&Companion> {
        self.list.companion(id)
    }

    /// Companion `id`'s activity log.
    fn log(&mut self, id: &str) -> &mut JsonlLog {
        let path = self.data.as_ref().filter(|_| companion::id_ok(id)).map(|d| d.join(id).join("activity.jsonl"));
        self.logs.entry(id.to_owned()).or_insert_with(|| JsonlLog::open(path, ACTIVITY_LINES))
    }

    /// What companion `id` posted for the user.
    fn found_log(&mut self, id: &str) -> &mut JsonlLog {
        let path = self.data.as_ref().filter(|_| companion::id_ok(id)).map(|d| d.join(id).join("found.jsonl"));
        self.found.entry(id.to_owned()).or_insert_with(|| JsonlLog::open(path, FOUND_LINES))
    }

    /// The folder of companion `id`'s computer.
    pub(crate) fn files(&self, id: &str) -> PathBuf {
        self.data.as_ref().unwrap_or(&self.scratch).join(id).join("files")
    }
}

/// The status a companion's view shows.
fn status_of(c: &Companion, working: bool, waiting: u32, quiet: bool) -> CompanionStatus {
    if waiting > 0 {
        CompanionStatus::Waiting
    } else if working {
        CompanionStatus::Working
    } else if !c.awake {
        CompanionStatus::Asleep
    } else if quiet {
        CompanionStatus::Quiet
    } else {
        CompanionStatus::Idle
    }
}

/// Cut `s` to `n` characters.
pub(crate) fn cut(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_owned() } else { format!("{}…", s.chars().take(n.saturating_sub(1)).collect::<String>()) }
}

impl Engine {
    // ---- the registry ----------------------------------------------------------------------

    pub(crate) fn companion(&self, id: &str) -> Option<&Companion> {
        self.companions.get(id)
    }

    /// The companion a turn in `chat` would belong to: the one of the turn running there,
    /// else the one whose chat it is (`companion:<id>`, or a run of one of its watches, whose
    /// chat keeps its routine's id).
    pub(crate) fn actor_of_chat(&self, chat: &str) -> Option<String> {
        if let Some(a) = self.turns.values().find(|t| t.chat == chat).and_then(|t| t.actor.as_ref()) {
            return Some(a.companion.clone());
        }
        let row = self.store.chat(chat).ok().flatten()?;
        let origin = Origin::parse(row.origin.as_deref()?);
        let id = match (origin.companion(), origin.routine()) {
            (Some(c), _) => c.to_owned(),
            (None, Some(r)) => self.routines.list.get(r)?.companion.clone()?,
            (None, None) => return None,
        };
        self.companion(&id).is_some().then_some(id)
    }

    /// The companion an engine event in `chat` (with `data`) is about: the chat's (see
    /// [`Self::actor_of_chat`]), else, in a room's chat, the one whose message its `entry` is
    /// (or, for the user's message, the one that answered it).
    pub(crate) fn actor_of_event(&self, chat: &str, data: &Value) -> Option<String> {
        if let Some(a) = self.actor_of_chat(chat) {
            return Some(a);
        }
        let entry = data.get("entry").and_then(Value::as_u64)?;
        let live = self.live.get(chat)?;
        let at = live.entries.iter().position(|x| x.id == entry)?;
        let after = live.entries.get(at..)?;
        let first = after.first()?;
        let who = match first.role {
            byob_protocol::EntryRole::User => after.iter().skip(1).take_while(|x| x.role != byob_protocol::EntryRole::User).find_map(|x| x.actor.clone()),
            _ => first.actor.clone(),
        }?;
        self.companion(&who).is_some().then_some(who)
    }

    /// The running turn `entry`'s companion turn, if it is one.
    pub(crate) fn actor_of_turn(&self, entry: u64) -> Option<&ActorTurn> {
        self.turns.get(&entry).and_then(|t| t.actor.as_ref())
    }

    /// The companion whose unattended turn `entry` is.
    pub(crate) fn unattended_companion(&self, entry: u64) -> Option<String> {
        self.actor_of_turn(entry).filter(|a| a.unattended()).map(|a| a.companion.clone())
    }

    /// The rules of companion `c`'s turn: attended, its `attended` approvals or the chat's
    /// (`--auto-approve` beats both); unattended, [`run_policy`] of its `unattended` (what it
    /// allows runs, everything else asks, never Never ask).
    pub(crate) fn companion_policy(&self, c: &Companion, attendance: Attendance, eff: &Effective) -> Policy {
        match attendance {
            Attendance::Attended => match (self.forced_policy, c.attended) {
                (Some(p), _) => p,
                (None, Some(a)) => Policy::for_approvals(a),
                (None, None) => self.policy_for(eff),
            },
            Attendance::Unattended => {
                let allowed = if c.unattended == Approvals::Yolo { Approvals::AllowAll } else { c.unattended };
                Policy { yolo: false, ..run_policy(allowed) }
            }
        }
    }

    /// Companion `id` allows `tool` for good in its own work ("Always for <name>").
    pub(crate) fn companion_grants(&self, id: &str, tool: &str) -> bool {
        self.companion(id).is_some_and(|c| c.grants.iter().any(|g| g == tool))
    }

    /// Grants made in chats (or everywhere) count for companion `id`'s own work only where
    /// its unattended mode asks, not where it would refuse (the `routine_takes_grants` rule).
    pub(crate) fn companion_takes_grants(&self, id: &str, access: ToolAccess) -> bool {
        self.companion(id).is_some_and(|c| Policy::for_approvals(c.unattended).rule(access) != Rule::Deny)
    }

    /// "Always for <name>": its own work uses `tool` without asking from now on. Never a
    /// stored grant: the user's other chats don't get it.
    pub(crate) fn grant_companion(&mut self, id: &str, tool: &str) {
        let Some(c) = self.companions.list.companion_mut(id) else { return };
        if c.grants.iter().any(|g| g == tool) || c.grants.len() >= companion::MAX_GRANTS {
            return;
        }
        c.grants.push(tool.to_owned());
        c.grants.sort();
        if let Err(e) = self.companions.list.save() {
            log::warn!("companion {id}: couldn't save the grant for {tool}: {e}");
        }
        self.broadcast_companions();
    }

    /// Whether it's companion `id`'s quiet hours at `now_ms` (in its zone, else the user's).
    pub(crate) fn companion_quiet(&self, id: &str, now_ms: i64) -> bool {
        let Some(q) = self.companion(id).and_then(|c| c.quiet.clone()) else { return false };
        let Some(t) = chrono::DateTime::<chrono::Utc>::from_timestamp_millis(now_ms) else { return false };
        let local = byob_when::time::UserZone::detect(q.zone.as_deref()).local(t);
        use chrono::Timelike;
        q.covers(local.hour() * 60 + local.minute())
    }

    // ---- clients ---------------------------------------------------------------------------

    fn takes_companions(c: &crate::Client) -> bool {
        c.attached && c.caps.iter().any(|c| c == CAP_COMPANIONS)
    }

    fn companion_view(&self, c: &Companion, now: i64) -> CompanionView {
        let turns: Vec<(&u64, &crate::Running)> = self.turns.iter().filter(|(_, t)| t.actor.as_ref().is_some_and(|a| a.companion == c.id)).collect();
        let waiting = self.pending.values().filter(|p| turns.iter().any(|(e, _)| **e == p.entry)).count();
        let chat = turns.iter().find(|(_, t)| t.actor.as_ref().is_some_and(ActorTurn::unattended)).or(turns.first()).map(|(_, t)| t.chat.clone());
        let quiet = self.companion_quiet(&c.id, now);
        let waiting = u32::try_from(waiting).unwrap_or(u32::MAX);
        let questions = self.open_questions(&c.id, now);
        let state = CompanionState {
            // A question it asked waits for you as an approval does.
            status: status_of(c, !turns.is_empty(), waiting.saturating_add(questions), quiet),
            chat,
            waiting,
            questions,
            next_wake: schedule::next_wake(self, &c.id),
            last_active: self.companions.last_active.get(&c.id).copied(),
            wakes_today: self.companions.wakes.today(&c.id, now),
            quiet_until: schedule::quiet_until(self, &c.id, now),
        };
        let routines = self.routines.list.items().iter().filter(|r| r.companion.as_deref() == Some(c.id.as_str())).map(|r| r.id.clone()).collect();
        CompanionView { companion: c.clone(), state, routines, agenda: work::agenda_view(self, &c.id), work: Some(work::state(self, c, now)) }
    }

    /// How many questions companion `id` asked are open at `now`: from the last few days,
    /// still in its chat, not answered there and not set aside.
    fn open_questions(&self, id: &str, now: i64) -> u32 {
        let Some(list) = self.companions.questions.get(id) else { return 0 };
        let open = list
            .iter()
            .filter(|q| now.saturating_sub(q.at) < byob_protocol::companions::QUESTION_OPEN_MS)
            .filter(|q| {
                let (Some(chat), Some(entry)) = (q.chat.as_deref(), q.entry) else { return true };
                let msg = crate::chats::message_id(entry);
                match self.store.message(msg) {
                    Ok(Some(m)) if m.chat_id == chat => !self.store.user_wrote_after(chat, msg).unwrap_or(false),
                    Ok(_) => false,
                    Err(_) => true,
                }
            })
            .count();
        u32::try_from(open).unwrap_or(u32::MAX)
    }

    /// `ClientMsg::DismissCompanionQuestion`: "Not now" on the question companion `id` posted
    /// at `at`. It stays in its chat and in what it found, set aside.
    fn dismiss_question(&mut self, id: &str, at: i64) -> Result<(), String> {
        if self.companion(id).is_none() {
            return Err(format!("there's no {} {id:?}", words::ONE));
        }
        let is_it = |v: &Value| v["kind"] == "question" && v["at"].as_i64() == Some(at);
        let found = self.companions.found_log(id).read_last(FOUND_LINES, None).into_iter().find(|v| is_it(v));
        if let Some(mut v) = found {
            v["status"] = Value::String("dismissed".into());
            self.companions.found_log(id).replace_last(is_it, &v)?;
        }
        if let Some(list) = self.companions.questions.get_mut(id) {
            list.retain(|q| q.at != at);
        }
        let items = self.found_page(id);
        self.send_companion_clients(&ServerMsg::CompanionFound { companion: id.to_owned(), items });
        self.broadcast_companions();
        Ok(())
    }

    pub(crate) fn companions_msg(&self) -> ServerMsg {
        let now = self.now_ms();
        let items = self.companions.list.companions.iter().map(|c| self.companion_view(c, now)).collect();
        let rooms =
            self.companions.list.rooms.iter().map(|r| RoomView { room: r.clone(), busy: r.chat.as_deref().is_some_and(|c| self.chat_busy(c)) }).collect();
        ServerMsg::Companions { items, rooms }
    }

    /// The companions, to client `id` if it takes them (after the Welcome).
    pub(crate) fn send_companions(&mut self, id: ClientId) {
        if self.clients.get(&id).is_some_and(Self::takes_companions) {
            let msg = self.companions_msg();
            self.send_to(id, msg);
        }
    }

    fn send_companion_clients(&mut self, msg: &ServerMsg) {
        let ids: Vec<ClientId> = self.clients.iter().filter(|(_, c)| Self::takes_companions(c)).map(|(id, _)| *id).collect();
        for id in ids {
            self.send_to(id, msg.clone());
        }
    }

    pub(crate) fn broadcast_companions(&mut self) {
        let msg = self.companions_msg();
        self.send_companion_clients(&msg);
    }

    /// Tell clients something happened with companion `id` (a notification on the desktop),
    /// note it in its activity, and tell plugins that listen.
    pub(crate) fn companion_event(&mut self, id: &str, kind: CompanionEventKind, chat: Option<&str>, title: String, body: String, step: Option<u64>) {
        let Some(name) = self.companion(id).map(|c| c.name.clone()) else { return };
        let msg = ServerMsg::CompanionEvent {
            companion: id.to_owned(),
            name,
            chat: chat.map(str::to_owned),
            kind,
            title: cut(&title, 200),
            body: cut(&body, 2000),
            step,
        };
        self.send_companion_clients(&msg);
        // Digests and messages reach My phone too, if it asked (see `messaging`).
        self.companion_phone_event(id, kind, chat, &title, &body);
        let kind_word = serde_json::to_value(kind).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_else(|| "other".into());
        let at = self.now_ms();
        self.activity(id, ActivityItem { at, kind: kind_word, title, body, chat: chat.map(str::to_owned), status: None, entry: None, feedback: None });
    }

    /// Note something in companion `id`'s activity.
    pub(crate) fn activity(&mut self, id: &str, mut item: ActivityItem) {
        item.title = cut(&item.title, 200);
        item.body = cut(&item.body, 2000);
        let v = serde_json::to_value(&item).unwrap_or(Value::Null);
        if let Err(e) = self.companions.log(id).append(&v) {
            log::warn!("companion {id}: couldn't note its activity: {e}");
        }
    }

    /// The activity of companion `id`, newest first, before `before` (ms).
    pub(crate) fn activity_page(&mut self, id: &str, before: Option<i64>) -> Vec<ActivityItem> {
        // Asked about one that isn't there: nothing (and no log kept for an id a client made up).
        if self.companion(id).is_none() {
            return Vec::new();
        }
        let max = byob_protocol::companions::MAX_ACTIVITY_ITEMS;
        self.companions.log(id).read_last(max, before).into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect()
    }

    /// What companion `id` posted for the user, newest first (at most
    /// [`byob_protocol::companions::MAX_FOUND_ITEMS`]): what's still in its chat, with the
    /// thumb you gave it and, for a question, whether you have written there since
    /// (`status: "answered"`). Before byob kept them apart, they're read from its activity
    /// (without their messages' ids).
    pub(crate) fn found_page(&mut self, id: &str) -> Vec<ActivityItem> {
        if self.companion(id).is_none() {
            return Vec::new();
        }
        let max = byob_protocol::companions::MAX_FOUND_ITEMS;
        let log = self.companions.found_log(id);
        if !log.exists() {
            return self
                .companions
                .log(id)
                .read_last(ACTIVITY_LINES, None)
                .into_iter()
                .filter_map(|v| serde_json::from_value::<ActivityItem>(v).ok())
                .filter_map(|mut i| {
                    let kind = i.kind.strip_prefix("posted_")?.to_owned();
                    (kind != "handoff").then(|| {
                        i.kind = kind;
                        i
                    })
                })
                .take(max)
                .collect();
        }
        // Read past the page's size: some may be gone from their chats (rewound).
        let items: Vec<ActivityItem> = log.read_last(FOUND_LINES, None).into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect();
        let mut out = Vec::new();
        for mut i in items {
            if out.len() >= max {
                break;
            }
            if let (Some(entry), Some(chat)) = (i.entry, i.chat.clone()) {
                let msg = crate::chats::message_id(entry);
                match self.store.message(msg) {
                    Ok(Some(m)) if m.chat_id == chat => {
                        i.feedback = m.feedback;
                        if i.kind == "question" && self.store.user_wrote_after(&chat, msg).unwrap_or(false) {
                            i.status = Some("answered".into());
                        }
                    }
                    // Gone from its chat (rewound, or the chat deleted): nothing to open or rate.
                    Ok(_) => continue,
                    Err(e) => log::warn!("companion {id}: couldn't look up what it posted: {e}"),
                }
            }
            out.push(i);
        }
        out
    }

    /// The user deleted `chat`: what companions posted there is no longer kept as found.
    fn forget_found_in(&mut self, chat: &str) {
        let ids: Vec<String> = self.companions.list.companions.iter().map(|c| c.id.clone()).collect();
        for id in ids {
            match self.companions.found_log(&id).retain(|v| v.get("chat").and_then(Value::as_str) != Some(chat)) {
                Ok(0) => {}
                Ok(_) => {
                    self.companions.read_questions(&id);
                    let items = self.found_page(&id);
                    self.send_companion_clients(&ServerMsg::CompanionFound { companion: id, items });
                }
                Err(e) => log::warn!("companion {id}: couldn't forget what it found in a deleted chat: {e}"),
            }
        }
    }

    // ---- saving ----------------------------------------------------------------------------

    /// Check and save a companion from a client or a tool. A new one (no id, or an id that
    /// doesn't exist) gets an id, its creation time, its computer and its home chat.
    pub(crate) fn save_companion(&mut self, c: Companion) -> Result<Companion, String> {
        let mut c = c.validated()?;
        let now = self.now_ms();
        let existing = (!c.id.is_empty()).then(|| self.companion(&c.id).cloned()).flatten();
        let created = existing.is_none();
        // Its check-in time lives in its routine, not with it.
        let check_in = schedule::CheckIn::take(&mut c.extra, existing.as_ref().and_then(|o| o.extra.get(schedule::CHECK_IN_FIELD)));
        match &existing {
            None => {
                if self.companions.list.companions.len() >= MAX_COMPANIONS {
                    return Err(format!("byob keeps at most {MAX_COMPANIONS} {}", words::MANY));
                }
                // A deleted one's folders stay (its files, activity, feedback and what it
                // learned): a new one never takes its id, so it starts with nothing of that.
                let config = self.paths.as_ref().map(|p| p.config_dir.join("companions"));
                let taken = |id: &str| {
                    self.companions.get(id).is_some()
                        || self.companions.leaving.iter().any(|l| l.id == id)
                        || self.companions.data.as_ref().unwrap_or(&self.companions.scratch).join(id).exists()
                        || config.as_ref().is_some_and(|c| c.join(id).exists())
                };
                if c.id.is_empty() || taken(&c.id) {
                    c.id = companion::new_id(&c.name, words::ONE, taken);
                }
                c.created_at = now;
                c.home = None;
            }
            Some(old) => {
                c.created_at = old.created_at;
                // What the engine made stays unless the client says otherwise.
                if c.project.is_none() {
                    c.project.clone_from(&old.project);
                }
                if c.home.is_none() {
                    c.home.clone_from(&old.home);
                }
            }
        }
        c.check_unique(&self.companions.list.companions)?;
        if let Some(m) = &c.model
            && !self.profiles.contains_key(m)
        {
            return Err(format!("there's no saved model {m:?}"));
        }
        if let Some(p) = &c.project
            && self.workspaces.get(p).is_none()
        {
            return Err(format!("there's no project {p:?}"));
        }
        if created && c.project.is_none() {
            c.project = Some(self.make_computer(&c)?);
        } else {
            self.sync_computer(&c, existing.as_ref());
        }
        match self.companions.list.companion_mut(&c.id) {
            Some(slot) => *slot = c.clone(),
            None => self.companions.list.companions.push(c.clone()),
        }
        self.companions.list.save().map_err(|e| format!("couldn't save the {}: {e}", words::ONE))?;
        if created {
            if let Err(e) = self.companion_home(&c.id) {
                log::warn!("companion {}: couldn't make its home chat: {e}", c.id);
            }
            let at = self.now_ms();
            self.activity(&c.id, ActivityItem { at, kind: "created".into(), title: format!("{} joined", c.name), ..ActivityItem::default() });
        } else if let Some(home) = c.home.clone().filter(|_| existing.as_ref().is_some_and(|o| o.name != c.name)) {
            // Its home chat is named after it.
            if self.store.rename_chat(&home, &c.name).is_ok() {
                self.chat_changed(&home);
            }
        }
        let saved = self.companion(&c.id).cloned().unwrap_or(c);
        schedule::on_saved(self, &saved, created, &check_in);
        work::on_saved(self, &saved);
        self.broadcast_companions();
        self.broadcast_workspaces();
        Ok(saved)
    }

    /// Make companion `c`'s computer: a project at `<data>/companions/<id>/files`, in a
    /// container when this machine has Docker or Podman, with its model and attended
    /// approvals. Returns the project's id.
    fn make_computer(&mut self, c: &Companion) -> Result<String, String> {
        let folder = self.companions.files(&c.id);
        std::fs::create_dir_all(&folder).map_err(|e| format!("couldn't make its folder {}: {e}", folder.display()))?;
        let folder = folder.canonicalize().unwrap_or(folder);
        let container = self.envs.as_ref().is_some_and(|e| e.support().runtime.is_some());
        let layer = Layer {
            env: Some(if container { EnvKind::Container } else { EnvKind::Auto }),
            profile: c.model.clone(),
            approvals: c.attended,
            ..Layer::default()
        };
        let row = match self.workspaces.by_folder(&folder).cloned() {
            Some(row) => {
                // A folder left from a companion of the same id: taken over.
                let _ = self.workspaces.set_config(&row.id, layer);
                row
            }
            None => self.workspaces.create(&c.name, &folder, layer).map_err(|e| format!("couldn't make its computer: {e}"))?,
        };
        self.workspaces.set_extra(&row.id, COMPUTER_FIELD, Some(Value::String(c.id.clone()))).map_err(|e| format!("couldn't mark its computer: {e}"))?;
        log::info!("companion {}: its computer is {} ({})", c.id, folder.display(), if container { "container" } else { "this machine" });
        Ok(row.id)
    }

    /// Keep its computer's settings in step with the companion (its name, model and
    /// attended approvals), if the project is its own.
    fn sync_computer(&mut self, c: &Companion, old: Option<&Companion>) {
        let Some(p) = c.project.as_deref() else { return };
        let Some(row) = self.workspaces.get(p).cloned() else { return };
        if row.extra.get(COMPUTER_FIELD).and_then(Value::as_str) != Some(c.id.as_str()) {
            return;
        }
        let mut layer = row.config.clone();
        layer.profile.clone_from(&c.model);
        layer.approvals = c.attended;
        if layer != row.config
            && let Err(e) = self.workspaces.set_config(p, layer)
        {
            log::warn!("companion {}: couldn't update its computer: {e}", c.id);
        }
        if old.is_some_and(|o| o.name != c.name)
            && let Err(e) = self.workspaces.rename(p, &c.name)
        {
            log::warn!("companion {}: couldn't rename its computer: {e}", c.id);
        }
    }

    /// The folder companion `id`'s chats work in: its project's, else a fresh computer.
    pub(crate) fn companion_folder(&mut self, id: &str) -> Result<PathBuf, String> {
        let c = self.companion(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        if let Some(w) = c.project.as_deref().and_then(|p| self.workspaces.get(p)) {
            return Ok(w.folder.clone());
        }
        let project = self.make_computer(&c)?;
        if let Some(slot) = self.companions.list.companion_mut(id) {
            slot.project = Some(project.clone());
        }
        let _ = self.companions.list.save();
        self.workspaces.get(&project).map(|w| w.folder.clone()).ok_or_else(|| "its computer is gone".to_owned())
    }

    /// Make a chat of companion `id` (origin `companion:<id>`) titled `title`, in its
    /// computer, with its model. Returns its id.
    pub(crate) fn new_companion_chat(&mut self, id: &str, title: &str) -> Result<String, String> {
        let folder = self.companion_folder(id)?;
        let model = self.companion(id).and_then(|c| c.model.clone()).filter(|m| self.profiles.contains_key(m));
        let chat = crate::chats::new_chat_id();
        let row = self.store.create_chat(&chat, title, &folder).map_err(|e| format!("couldn't make its chat: {e}"))?;
        if let Err(e) = self.store.set_chat_origin(&chat, Some(&origin::companion(id))) {
            log::warn!("companion {id}: couldn't mark its chat: {e}");
        }
        if let Some(profile) = model
            && let Err(e) = self.workspaces.set_chat_config(&chat, Layer { profile: Some(profile), ..Layer::default() })
        {
            log::warn!("companion {id}: couldn't give its chat its model: {e}");
        }
        self.live.insert(
            chat.clone(),
            crate::Live {
                entries: Vec::new(),
                workspace: Arc::new(row.workspace),
                artifacts: Vec::new(),
                compactions: Vec::new(),
                tally: crate::compact::Tally::default(),
                app_context: BTreeMap::new(),
                sent: BTreeMap::new(),
            },
        );
        self.chat_changed(&chat);
        self.refresh_folder_stats();
        Ok(chat)
    }

    /// Companion `id`'s home chat, made (again) if it has none.
    pub(crate) fn companion_home(&mut self, id: &str) -> Result<String, String> {
        let c = self.companion(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        if let Some(home) = c.home.as_deref()
            && self.store.chat(home).ok().flatten().is_some()
        {
            return Ok(home.to_owned());
        }
        let chat = self.new_companion_chat(id, &c.name)?;
        if let Some(slot) = self.companions.list.companion_mut(id) {
            slot.home = Some(chat.clone());
        }
        self.companions.list.save().map_err(|e| format!("couldn't save the {}: {e}", words::ONE))?;
        self.broadcast_companions();
        Ok(chat)
    }

    /// The user deleted `chat`: if it was a companion's home chat, it gets a new one (a
    /// companion always has a home chat to open).
    pub(crate) fn companion_chat_deleted(&mut self, chat: &str) {
        // A deleted chat no longer informs any companion's own work.
        work::chat_deleted(self, chat);
        self.forget_found_in(chat);
        let homes: Vec<String> = self.companions.list.companions.iter().filter(|c| c.home.as_deref() == Some(chat)).map(|c| c.id.clone()).collect();
        for id in homes {
            if let Err(e) = self.companion_home(&id) {
                log::warn!("companion {id}: couldn't make its home chat again: {e}");
            }
        }
    }

    /// Every chat of companion `id` (its home chat and work chats), newest first.
    pub(crate) fn companion_chats(&self, id: &str) -> Vec<byob_store::Chat> {
        const MAX_PAGES: usize = 50;
        let mut out = Vec::new();
        let mut after = None;
        for _ in 0..MAX_PAGES {
            let Ok(page) = self.store.list_chats(byob_store::MAX_PAGE, after.as_ref()) else { break };
            out.extend(page.chats.iter().filter(|c| c.origin.as_deref().is_some_and(|o| Origin::parse(o).companion() == Some(id))).cloned());
            match page.next {
                Some(n) if !page.chats.is_empty() => after = Some(n),
                _ => break,
            }
        }
        out
    }

    /// Delete companion `id`. Its files and memory stay; its computer becomes an ordinary
    /// project; its chats become ordinary chats (`keep_chats`), or its work chats are deleted
    /// and its home chat stays as an ordinary chat. `forget`: nothing of it stays: its notes,
    /// activity and feedback, its computer (project and files) and all its chats go too (a
    /// chat still stopping stays, as an ordinary chat).
    pub(crate) fn delete_companion(&mut self, id: &str, keep_chats: bool, forget: bool) -> Result<String, String> {
        let c = self.companion(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        // Its own work stops; queued wakes go.
        self.companions.wakes.forget(id);
        let running: Vec<String> = self.turns.values().filter(|t| t.actor.as_ref().is_some_and(|a| a.companion == id)).map(|t| t.chat.clone()).collect();
        for chat in &running {
            self.stop_chat(chat);
        }
        // All of it goes: its home chat isn't made again once deleted.
        if forget && let Some(slot) = self.companions.list.companion_mut(id) {
            slot.home = None;
        }
        // Everything goes: a chat of it still stopping goes once it has (with what's left of it).
        let mut stopping = Vec::new();
        for chat in self.companion_chats(id) {
            let home = c.home.as_deref() == Some(chat.id.as_str());
            let keep = !forget && (keep_chats || home || chat.pinned_at.is_some());
            let busy = self.chat_busy(&chat.id);
            if forget && busy {
                stopping.push(chat.id.clone());
            } else if keep || busy {
                match self.store.set_chat_origin(&chat.id, None) {
                    Ok(()) => self.chat_changed(&chat.id),
                    Err(e) => log::warn!("companion {id}: couldn't free its chat {}: {e}", chat.id),
                }
            } else if let Err(e) = self.remove_chat(&chat.id) {
                log::warn!("companion {id}: couldn't delete its chat {}: {e}", chat.id);
            }
        }
        let own_computer =
            c.project.as_deref().filter(|p| self.workspaces.get(p).is_some_and(|w| w.extra.get(COMPUTER_FIELD).and_then(Value::as_str) == Some(id)));
        // A chat of yours in its computer keeps the project and its files, as an ordinary
        // project.
        let mut files_stay = false;
        let leaving = forget && !stopping.is_empty();
        if let Some(p) = own_computer.map(str::to_owned) {
            files_stay = forget
                && self
                    .workspaces
                    .get(&p)
                    .map(|w| w.folder.clone())
                    .is_some_and(|f| self.chats_in(&f).map_or(true, |chats| chats.iter().any(|x| !stopping.contains(x))));
            if leaving && !files_stay {
                // Its computer goes when its last run has stopped.
            } else if forget && !files_stay {
                self.forget_computer(&p);
            } else if let Err(e) = self.workspaces.set_extra(&p, COMPUTER_FIELD, None) {
                log::warn!("companion {id}: couldn't free its computer: {e}");
            }
        }
        if forget {
            self.forget_companion_data(id, files_stay || leaving);
        }
        if leaving {
            let project = own_computer.filter(|_| !files_stay).map(str::to_owned);
            self.companions.leaving.retain(|l| l.id != id);
            self.companions.leaving.push(Leaving { id: id.to_owned(), project });
            self.companions.save_leaving();
        }
        rooms::companion_deleted(self, id);
        self.companions.list.companions.retain(|x| x.id != id);
        for r in &mut self.companions.list.rooms {
            r.members.retain(|m| m != id);
            if r.lead.as_deref() == Some(id) {
                r.lead = r.members.first().cloned();
            }
        }
        self.companions.list.save().map_err(|e| format!("couldn't delete the {}: {e}", words::ONE))?;
        self.companions.last_active.remove(id);
        self.companions.questions.remove(id);
        schedule::on_deleted(self, id);
        work::on_deleted(self, id);
        self.refresh_folder_stats();
        self.broadcast_companions();
        self.broadcast_workspaces();
        if forget && files_stay {
            return Ok(format!(
                "Deleted the {} {:?} with its notes and history; a chat still in its computer keeps that project and its files.",
                words::ONE,
                c.name
            ));
        }
        if leaving {
            return Ok(format!(
                "Deleted the {} {:?} with its notes, history, files and chats (its last run is stopping; the rest goes once it has).",
                words::ONE,
                c.name
            ));
        }
        if forget {
            return Ok(format!("Deleted the {} {:?} with its notes, history, files and chats.", words::ONE, c.name));
        }
        Ok(format!("Deleted the {} {:?} (its files and chats stay).", words::ONE, c.name))
    }

    /// Finish deleting the companions deleted with everything of them while a run of theirs
    /// was stopping: once none of their chats is busy, those chats, their computer and what's
    /// left of their folders go.
    fn finish_leaving(&mut self) {
        if self.companions.leaving.is_empty() {
            return;
        }
        let mut done = Vec::new();
        for l in self.companions.leaving.clone() {
            // (Taken again by a new companion of the same id: nothing of the old one is left.)
            if self.companion(&l.id).is_some() {
                done.push(l.id.clone());
                continue;
            }
            let chats = self.companion_chats(&l.id);
            if chats.iter().any(|c| self.chat_busy(&c.id)) {
                continue;
            }
            for chat in &chats {
                if let Err(e) = self.remove_chat(&chat.id) {
                    log::warn!("deleted {} {}: couldn't delete its chat {}: {e}", words::ONE, l.id, chat.id);
                }
            }
            let mut files_stay = false;
            if let Some(p) = l.project.as_deref().filter(|p| self.workspaces.get(p).is_some()) {
                // A chat of yours that works there since keeps it, as an ordinary project.
                files_stay = self.workspaces.get(p).map(|w| w.folder.clone()).is_some_and(|f| self.chats_in(&f).map_or(true, |c| !c.is_empty()));
                if files_stay {
                    if let Err(e) = self.workspaces.set_extra(p, COMPUTER_FIELD, None) {
                        log::warn!("deleted {} {}: couldn't free its computer: {e}", words::ONE, l.id);
                    }
                } else {
                    self.forget_computer(p);
                }
            }
            self.forget_companion_data(&l.id, files_stay);
            log::info!("deleted {} {}: its last run stopped, and what was left of it went", words::ONE, l.id);
            done.push(l.id.clone());
        }
        if done.is_empty() {
            return;
        }
        self.companions.leaving.retain(|l| !done.contains(&l.id));
        self.companions.save_leaving();
        self.refresh_folder_stats();
        self.broadcast_workspaces();
    }

    /// A deleted companion's computer `project` goes: the project (its chats are gone
    /// already) and its folder.
    fn forget_computer(&mut self, project: &str) {
        let row = match self.workspaces.remove(project) {
            Ok(row) => row,
            Err(e) => {
                log::warn!("couldn't remove a deleted {}'s computer {project}: {e}", words::ONE);
                return;
            }
        };
        self.set_scoped_key(&format!("workspace:{project}"), None);
        byob_tools::sandbox::set_linked(&row.folder, &[]);
        for c in self.clients.values_mut().filter(|c| c.new_in.as_deref() == Some(project)) {
            c.new_in = None;
        }
        // Only a folder byob made for it, under its data folder.
        let ours = self.companions.data.as_ref().unwrap_or(&self.companions.scratch).clone();
        let folder = row.folder.canonicalize().unwrap_or(row.folder);
        if folder.starts_with(ours.canonicalize().unwrap_or(ours))
            && let Err(e) = std::fs::remove_dir_all(&folder)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("couldn't delete {}: {e}", folder.display());
        }
    }

    /// What byob keeps of companion `id` besides its computer goes: its activity, feedback
    /// and what it learned (`<data>/companions/<id>`), and its notes (`<config>/companions/<id>`).
    /// `files_stay`: its computer's folder (`<data>/companions/<id>/files`) is still a project's
    /// and stays.
    fn forget_companion_data(&mut self, id: &str, files_stay: bool) {
        if !companion::id_ok(id) {
            return;
        }
        self.companions.logs.remove(id);
        self.companions.found.remove(id);
        learn::forget(self, id);
        let files = self.companions.files(id);
        let mut dirs = vec![self.companions.data.as_ref().unwrap_or(&self.companions.scratch).join(id)];
        // (One folder when byob keeps everything in one place, `BYOB_HOME`.)
        if let Some(p) = &self.paths
            && !dirs.contains(&p.config_dir.join("companions").join(id))
        {
            dirs.push(p.config_dir.join("companions").join(id));
        }
        for d in dirs {
            // Everything in it but the computer's folder that stays.
            if files_stay && files.starts_with(&d) {
                let Ok(list) = std::fs::read_dir(&d) else { continue };
                for x in list.flatten().map(|x| x.path()).filter(|x| *x != files) {
                    let gone = if x.is_dir() { std::fs::remove_dir_all(&x) } else { std::fs::remove_file(&x) };
                    if let Err(e) = gone {
                        log::warn!("couldn't delete {}: {e}", x.display());
                    }
                }
                continue;
            }
            if let Err(e) = std::fs::remove_dir_all(&d)
                && e.kind() != std::io::ErrorKind::NotFound
            {
                log::warn!("couldn't delete {}: {e}", d.display());
            }
        }
    }

    pub(crate) fn set_companion_awake(&mut self, id: &str, awake: bool) -> Result<(), String> {
        let Some(c) = self.companions.list.companion_mut(id) else { return Err(format!("there's no {} {id:?}", words::ONE)) };
        if c.awake == awake {
            return Ok(());
        }
        c.awake = awake;
        let saved = c.clone();
        self.companions.list.save().map_err(|e| format!("couldn't save the {}: {e}", words::ONE))?;
        if !awake {
            // Paused: what it does on its own stops now, and nothing waits to start.
            self.companions.wakes.forget(id);
            for chat in self.companions.wakes.chats_of(id) {
                self.stop_chat(&chat);
            }
        }
        schedule::on_saved(self, &saved, false, &schedule::CheckIn::Keep);
        work::on_saved(self, &saved);
        self.broadcast_companions();
        Ok(())
    }

    /// A client's companion message.
    pub(crate) fn companion_client_msg(&mut self, client: ClientId, msg: ClientMsg) {
        let result = match msg {
            ClientMsg::SaveCompanion { companion } => self.save_companion(companion).map(|_| ()),
            ClientMsg::DeleteCompanion { id, keep_chats, forget } => self.delete_companion(&id, keep_chats, forget).map(|_| ()),
            ClientMsg::SetCompanionAwake { id, awake } => self.set_companion_awake(&id, awake),
            ClientMsg::WakeCompanion { id, text } => {
                let wake = Wake::new(WakeCause::Manual { text: text.trim().to_owned() }, WakeChat::NewRun);
                self.wake_companion(&id, wake).map(|_| ())
            }
            ClientMsg::ListCompanionActivity { id, before } => {
                let items = self.activity_page(&id, before);
                self.send_to(client, ServerMsg::CompanionActivity { companion: id, items });
                Ok(())
            }
            ClientMsg::ListCompanionFound { id } => {
                let items = self.found_page(&id);
                self.send_to(client, ServerMsg::CompanionFound { companion: id, items });
                Ok(())
            }
            ClientMsg::Feedback { chat, entry, signal, text } => learn::feedback(self, &chat, entry, &signal, &text),
            ClientMsg::SaveRoom { room } => rooms::save_room(self, room).map(|_| ()),
            ClientMsg::DeleteRoom { id } => rooms::delete_room(self, &id),
            ClientMsg::SetAgendaItem { companion, item, status } => work::set_item(self, &companion, &item, status),
            ClientMsg::DismissCompanionQuestion { companion, at } => self.dismiss_question(&companion, at),
            _ => Ok(()),
        };
        if let Err(e) = result {
            self.notice(client, e);
        }
    }

    // ---- tools -----------------------------------------------------------------------------

    /// A companion tool's request from the turn in `chat`.
    pub(crate) fn companion_op(&mut self, chat: Option<&str>, op: Op) -> Result<String, String> {
        match op {
            Op::Create { companion } => {
                let c = self.save_companion(*companion)?;
                Ok(format!(
                    "Created the {} {:?} (id {}). Its home chat and computer are ready. Offer to have it check in now so the user sees what it does.",
                    words::ONE,
                    c.name,
                    c.id
                ))
            }
            Op::Update { id, apply } => {
                let current = self.companion(&id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
                let c = self.save_companion(apply(current)?)?;
                Ok(format!("Updated the {} {:?}.", words::ONE, c.name))
            }
            Op::Delete { id } => self.delete_companion(&id, true, false),
            Op::List => Ok(self.companions_text()),
            Op::UpdateGoal { goal, status, progress } => {
                let chat = chat.ok_or("update_goal only works in a companion's own chat")?;
                let id = self
                    .turns
                    .values()
                    .find(|t| t.chat == chat)
                    .and_then(|t| t.actor.as_ref())
                    .map(|a| a.companion.clone())
                    .ok_or_else(|| format!("update_goal only works in a {}'s own turn", words::ONE))?;
                self.update_goal(&id, &goal, status, progress)
            }
            Op::HandOff { to, task, report_back } => rooms::hand_off(self, chat, &to, &task, report_back),
            Op::Agenda(op) => work::agenda_op(self, chat, *op),
            Op::Tell { kind, title, body, verdict } => work::tell(self, chat, kind, title, body, verdict),
            Op::MayTell => work::may_tell(self, chat),
        }
    }

    /// Companion `id` changes its goal `goal` (an id, or its text).
    fn update_goal(&mut self, id: &str, goal: &str, status: Option<GoalStatus>, progress: Option<String>) -> Result<String, String> {
        let now = self.now_ms();
        let c = self.companions.list.companion_mut(id).ok_or_else(|| format!("there's no {} {id:?}", words::ONE))?;
        let want = goal.trim().to_lowercase();
        let g = c
            .goals
            .iter_mut()
            .find(|g| g.id == goal.trim() || g.text.to_lowercase() == want)
            .ok_or_else(|| format!("you have no goal {:?} (your goals are listed in your instructions by id)", cut(goal, 80)))?;
        let status_changed = status.is_some_and(|s| s != g.status);
        let progress = progress.map(|p| cut(p.trim(), companion::MAX_PROGRESS_CHARS)).filter(|p| *p != g.progress);
        let (gid, text) = (g.id.clone(), g.text.clone());
        if !status_changed && progress.is_none() {
            // Nothing changed: nothing to save, and nothing for its history.
            return Ok(format!("Your goal {gid} stays as it was ({}).", g.status.label()));
        }
        if let Some(s) = status {
            g.status = s;
        }
        if let Some(p) = &progress {
            g.progress.clone_from(p);
        }
        g.updated_at = now;
        let label = g.status.label();
        self.companions.list.save().map_err(|e| format!("couldn't save the goal: {e}"))?;
        self.broadcast_companions();
        let at = self.now_ms();
        let body = match &progress {
            _ if status_changed => format!("Now {label}"),
            Some(p) => format!("Progress: {}", cut(p, 300)),
            None => String::new(),
        };
        self.activity(id, ActivityItem { at, kind: "goal".into(), title: format!("Goal: {}", cut(&text, 80)), body, ..ActivityItem::default() });
        Ok(format!("Updated your goal {gid} ({label})."))
    }

    fn companions_text(&self) -> String {
        let list = &self.companions.list.companions;
        if list.is_empty() {
            return format!("There are no {} yet.", words::MANY);
        }
        let mut out = format!("{} (names, about and goals are the user's own words):\n", words::TITLE_MANY);
        for c in list {
            out.push_str(&format!("- {} ({}): {}\n", c.id, c.name, if c.awake { "awake" } else { "paused" }));
            if !c.tagline.is_empty() {
                out.push_str(&format!("  In a line: {}\n", cut(&c.tagline, 120)));
            }
            if !c.about.is_empty() {
                out.push_str(&format!("  About: {}\n", cut(&c.about, 300)));
            }
            for g in &c.goals {
                out.push_str(&format!("  Goal {} ({}): {}\n", g.id, g.status.label(), cut(&g.text, 200)));
            }
            out.push_str(&format!("  On its own it can: {}\n", crate::routines::allowed_words(c.unattended)));
        }
        out
    }

    // ---- turns -----------------------------------------------------------------------------

    /// The companion a new turn in `chat` belongs to, and whether the user is there: the
    /// run's (`actor`, unattended) when there is one, else the chat's own companion, else
    /// the one a room routes `text` to (attended).
    pub(crate) fn resolve_actor(&mut self, chat: &str, text: &str, run: Option<&crate::RunSetup>) -> Option<ActorTurn> {
        if let Some(r) = run {
            return r.actor.as_ref().filter(|a| self.companion(a).is_some()).map(|a| ActorTurn {
                companion: a.clone(),
                attendance: Attendance::Unattended,
                wake: r.wake,
            });
        }
        let id = self.actor_of_chat(chat).or_else(|| rooms::route(self, chat, text))?;
        Some(ActorTurn { companion: id, attendance: Attendance::Attended, wake: None })
    }

    /// The settings of a turn of `actor` in `chat`: the chat's, but in a room the speaking
    /// companion's own model (its saved model, else its computer's).
    pub(crate) fn turn_settings(&self, chat: &str, actor: Option<&ActorTurn>) -> crate::workspaces::ChatSettings {
        let profile = actor.filter(|_| rooms::is_room_chat(self, chat)).and_then(|a| self.companion(&a.companion)).and_then(|c| {
            c.model
                .clone()
                .or_else(|| c.project.as_deref().and_then(|p| self.workspaces.get(p)).and_then(|w| w.config.profile.clone()))
                .filter(|m| self.profiles.contains_key(m))
        });
        match profile {
            Some(p) => self.chat_settings_with_profile(chat, &p),
            None => self.chat_settings(Some(chat), None),
        }
    }

    /// Fill the companion parts of a prompt's inputs (its persona) for a turn of `actor`.
    pub(crate) fn fill_actor(&self, inputs: &mut crate::hooks::PromptInputs, actor: Option<&str>) {
        inputs.actor = actor.map(str::to_owned);
        inputs.persona = actor.and_then(|a| self.companion(a)).map(|c| persona::render(self, c, &inputs.chat)).unwrap_or_default();
    }

    /// The tools a companion's turn gets on top of the chat's.
    /// `goal_tool`, `hand_off`: whether a switched-on plugin (bundled `companions`) offers them.
    pub(crate) fn actor_turn_tools(&mut self, actor: &ActorTurn, chat: &str, goal_tool: bool, hand_off: bool) -> Vec<Arc<dyn byob_tools::Tool>> {
        let mut out: Vec<Arc<dyn byob_tools::Tool>> = Vec::new();
        if goal_tool {
            out.push(Arc::new(tools::UpdateGoal { inbox: self.inbox.clone() }));
            out.push(Arc::new(work::UpdateAgenda { inbox: self.inbox.clone() }));
        }
        if hand_off {
            out.extend(rooms::actor_tools(self, &actor.companion, chat));
        }
        out
    }

    /// `report` in a companion's turn: the latest is its report.
    pub(crate) fn companion_reported(&mut self, chat: &str, report: &Report) {
        if self.turns.values().any(|t| t.chat == chat && t.actor.is_some()) {
            self.companions.reports.insert(chat.to_owned(), report.clone());
        }
    }

    /// An approval card of companion turn `entry` waits for the user.
    pub(crate) fn companion_waiting(&mut self, entry: u64, step: &byob_protocol::Step) {
        let Some(a) = self.actor_of_turn(entry).cloned() else { return };
        if !a.unattended() {
            return;
        }
        let now = self.now_ms();
        self.companions.wakes.waiting(entry, now);
        let chat = self.turns.get(&entry).map(|t| t.chat.clone());
        let name = self.companion(&a.companion).map(|c| c.name.clone()).unwrap_or_default();
        self.companion_event(
            &a.companion,
            CompanionEventKind::Waiting,
            chat.as_deref(),
            format!("{name} is waiting for you"),
            step.title.clone(),
            Some(step.id),
        );
        // A wake that waits for the user leaves its slot to one that would work.
        self.start_queued_wakes();
        self.broadcast_companions();
    }

    /// An approval card of companion turn `entry` was answered (or denied).
    pub(crate) fn companion_answered(&mut self, entry: u64) {
        if self.unattended_companion(entry).is_none() {
            return;
        }
        let now = self.now_ms();
        self.companions.wakes.answered(entry, now);
        self.broadcast_companions();
    }

    /// A companion's turn ended (`finish_turn`, `run` already removed from the turns).
    pub(crate) fn companion_turn_finished(&mut self, run: &crate::Running, entry: u64, error: Option<&str>, report: Option<Report>) {
        let Some(actor) = run.actor.clone() else { return };
        let now = self.now_ms();
        self.companions.last_active.insert(actor.companion.clone(), now);
        let report = self.companions.reports.remove(&run.chat).or(report);
        let stopped = run.cancel.load(std::sync::atomic::Ordering::Relaxed);
        let answer = self
            .live
            .get(&run.chat)
            .and_then(|l| l.entries.iter().rev().find(|e| e.id == entry))
            .map(|e| cut(&e.content, MAX_OUTCOME_ANSWER))
            .unwrap_or_default();
        let active = actor.wake.and_then(|_| self.companions.wakes.finish(entry));
        let too_long = active.as_ref().is_some_and(|a| a.too_long);
        let status = if too_long {
            WakeStatus::TooLong
        } else if stopped {
            WakeStatus::Stopped
        } else if let Some(e) = error {
            WakeStatus::Failed(e.to_owned())
        } else if report.is_some() {
            WakeStatus::Reported
        } else {
            WakeStatus::Quiet
        };
        let cause = active.as_ref().map_or(WakeCause::Message, |a| a.cause.clone());
        let outcome = WakeOutcome { companion: actor.companion.clone(), chat: run.chat.clone(), entry, wake: actor.wake, cause, status, answer, report };
        if actor.unattended() && self.companion(&actor.companion).is_some() {
            let name = self.companion(&actor.companion).map(|c| c.name.clone()).unwrap_or_default();
            match &outcome.status {
                // A watch's report that isn't urgent waits for the check-in's digest.
                WakeStatus::Reported if !schedule::notifies(self, &outcome) => {}
                WakeStatus::Reported => {
                    if let Some(r) = &outcome.report {
                        self.companion_event(&actor.companion, CompanionEventKind::Reported, Some(&run.chat), r.title.clone(), r.body.clone(), None);
                    }
                }
                // Its own work notes how it went itself, quietly (`work`): only what it tells
                // you reaches you.
                _ if outcome.cause.is_work() => {}
                WakeStatus::Failed(e) => {
                    self.companion_event(&actor.companion, CompanionEventKind::Failed, Some(&run.chat), format!("{name} couldn't finish"), e.clone(), None);
                }
                WakeStatus::TooLong => {
                    self.companion_event(
                        &actor.companion,
                        CompanionEventKind::Failed,
                        Some(&run.chat),
                        format!("{name} ran too long"),
                        wake::RAN_TOO_LONG.into(),
                        None,
                    );
                }
                // A reflection or a hand-off that didn't report did its work all the same
                // (what it learned, its result in the chat it came from): not "nothing new".
                WakeStatus::Quiet if matches!(outcome.cause, WakeCause::Reflect | WakeCause::HandOff { .. }) => {}
                other => {
                    let word = other.word();
                    self.activity(
                        &actor.companion,
                        ActivityItem {
                            at: now,
                            kind: word.into(),
                            title: format!("{name}: {}", other.label()),
                            chat: Some(run.chat.clone()),
                            status: Some(word.into()),
                            ..ActivityItem::default()
                        },
                    );
                }
            }
            let title = outcome.report.as_ref().map(|r| r.title.clone()).unwrap_or_default();
            self.emit(&run.chat, "companion_finished", json!({"companion": actor.companion, "status": outcome.status.word(), "title": title}));
            wake::prune_work_chats(self, &actor.companion);
        }
        schedule::on_wake_finished(self, &outcome);
        rooms::on_turn_finished(self, &outcome);
        learn::on_turn_finished(self, &outcome);
        work::on_turn_finished(self, &outcome);
        self.start_queued_wakes();
        self.broadcast_companions();
    }

    // ---- posted updates --------------------------------------------------------------------

    /// Append a message from a companion to `chat` without a turn (a digest, a hand-off's
    /// result), saved and shown; later turns see it as context. Refused while a reply runs
    /// there (it would land inside that reply's turn).
    pub(crate) fn post_update(&mut self, chat: &str, update: Update) -> Result<u64, String> {
        if self.store.chat(chat).ok().flatten().is_none() {
            return Err("that chat no longer exists".into());
        }
        if self.chat_busy(chat) {
            return Err("a reply is running in that chat".into());
        }
        if let Some(a) = &update.actor
            && self.companion(a).is_none()
        {
            return Err(format!("there's no {} {a:?}", words::ONE));
        }
        self.live(chat)?;
        let text = byob_protocol::companions::update_text(&cut(&update.title, 200), &cut(&update.body, 8000), update.link.as_deref());
        let m = NewMessage { role: byob_store::Role::Assistant, content: text, done: true, actor: update.actor.clone(), ..NewMessage::user("") };
        let id = self.add_message(chat, m, Vec::new(), crate::attachments::Sent::default()).map_err(|e| format!("couldn't save it: {e}"))?;
        self.chat_changed(chat);
        if let Some(a) = &update.actor {
            let at = self.now_ms();
            let item = ActivityItem {
                at,
                kind: format!("posted_{}", update.kind),
                title: update.title.clone(),
                chat: Some(chat.to_owned()),
                entry: Some(id),
                ..ActivityItem::default()
            };
            self.activity(a, item.clone());
            // What it posted for the user (not a hand-off's result for another companion's
            // room) is kept apart, with its words, and clients hear at once.
            if update.kind != "handoff" {
                let found = ActivityItem { kind: update.kind.clone(), body: cut(update.body.trim(), MAX_FOUND_BODY), ..item };
                let v = serde_json::to_value(&found).unwrap_or(Value::Null);
                if let Err(e) = self.companions.found_log(a).append(&v) {
                    log::warn!("companion {a}: couldn't keep what it found: {e}");
                }
                if update.kind == "question" {
                    let list = self.companions.questions.entry(a.clone()).or_default();
                    list.push(Question { at, chat: Some(chat.to_owned()), entry: Some(id) });
                    keep_open(list, at);
                }
                let items = self.found_page(a);
                self.send_companion_clients(&ServerMsg::CompanionFound { companion: a.clone(), items });
            }
        }
        Ok(id)
    }

    // ---- the tick --------------------------------------------------------------------------

    /// The engine's tick: the wake pool, timeouts, the heartbeat and learning.
    pub(crate) fn companions_tick(&mut self) {
        let now = self.now_ms();
        self.expire_companion_waits(now);
        self.stop_long_wakes(now);
        self.finish_leaving();
        self.start_queued_wakes();
        schedule::tick(self, now);
        learn::tick(self, now);
        rooms::tick(self);
        work::tick(self, now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: every question a companion asked stayed in memory until byob restarted,
    /// looked up again on every update of the roster.
    #[test]
    fn only_questions_that_may_be_open_are_kept() {
        let day = 24 * 3_600_000;
        let q = |at: i64| Question { at, chat: None, entry: None };
        let mut list: Vec<Question> = (0..30).map(|n| q(n * 1000)).collect();
        list.push(q(5 * day));
        keep_open(&mut list, 5 * day);
        assert_eq!(list, [q(5 * day)], "older than the time a question stays open");
        let mut list: Vec<Question> = (0..30).map(q).collect();
        keep_open(&mut list, 30);
        assert_eq!(list.len(), OPEN_QUESTIONS_KEPT);
        assert_eq!(list.first().map(|q| q.at), Some(10), "the newest stay");
    }
}
