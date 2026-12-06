//! Rooms: several companions and the user in one chat, and hand-offs between companions.
//!
//! - **A room** ([`Room`], kept with the companions) has its own chat (origin `room:<id>`, in a
//!   folder of its own, titled with its name). A message there is answered by the companion
//!   it @mentions first (`@Wren`, case-insensitive, a whole name), else by the room's lead,
//!   else by its first member ([`route`]). Up to [`MAX_SPEAKERS`] mentioned companions answer
//!   one after the other: each next one gets a turn of its own with no new message from the
//!   user, only a hidden note that it's its turn ([`room_turn`]). Those turns are attended:
//!   the user asked.
//! - **Who said what.** In a companion's turn, earlier replies by other companions reach the
//!   model as user messages starting `[Ada]: ` ([`shape_history`]), and its persona says who
//!   else is in the room ([`persona_extra`]).
//! - **Hand-offs.** Every companion turn (home chat, work chat or room) gets `hand_off`
//!   ([`HandOffTool`]) while there's another companion: it wakes the other one with the task
//!   in a work chat of its own (an unattended wake: what it may not do alone waits for the
//!   user, as in any wake), answers at once, and when that wake ends its answer is posted
//!   back where the task came from as a message from it ([`on_turn_finished`]). Chains go at
//!   most [`MAX_HANDOFF_DEPTH`] deep, and a chat hands off at most [`MAX_HANDOFFS_PER_HOUR`]
//!   tasks an hour.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::sync::mpsc::Sender;

use byob_protocol::EntryRole;
use byob_protocol::companions::{ActivityItem, CompanionEventKind};
use byob_tools::{Access, Tool, ToolContext, ToolOutput, ToolSpec};
use byob_types::companion::{self, MAX_ROOMS, Room, words};
use byob_types::origin;
use serde_json::{Value, json};

use super::{Op, Update, Wake, WakeCause, WakeChat, WakeOutcome, WakeStatus, cut};
use crate::{Engine, Input};

/// The tool's name.
pub const HAND_OFF: &str = "hand_off";
/// Deepest chain of hand-offs (Ada → Wren → Robin → Finch; Finch can't hand on).
pub const MAX_HANDOFF_DEPTH: u8 = 3;
/// Most hand-offs from one chat in an hour.
pub const MAX_HANDOFFS_PER_HOUR: usize = 10;
/// Longest task (characters).
pub const MAX_TASK_CHARS: usize = 4000;
/// Most companions that answer one message in a room (the first @mention and up to two more).
pub const MAX_SPEAKERS: usize = 3;
/// Longest hand-off result posted back (characters).
const MAX_RESULT_CHARS: usize = 3000;
/// Hand-offs remembered while their wake hasn't ended (oldest go first).
const MAX_OPEN_HANDOFFS: usize = 256;
/// Updates kept while their chat is busy.
const MAX_HELD_POSTS: usize = 64;
const HOUR_MS: i64 = 60 * 60 * 1000;

/// A task one companion handed another, until the receiving wake ends.
#[derive(Debug, Clone)]
struct HandOff {
    /// Who handed it (id) and who took it.
    from: String,
    to: String,
    /// Where it was handed from (where the result goes).
    origin_chat: String,
    task: String,
    report_back: bool,
    depth: u8,
    at: i64,
}

/// What rooms keep while byob runs.
#[derive(Default)]
pub(crate) struct Rooms {
    /// Companions still to answer the last message in a room chat, in order.
    pending: BTreeMap<String, VecDeque<String>>,
    /// The room turn being started: (chat, companion, its note).
    starting: Option<(String, String, String)>,
    /// Open hand-offs, by the wake that took them.
    handoffs: BTreeMap<u64, HandOff>,
    /// When each chat handed off a task (ms), for the hourly limit.
    sent: BTreeMap<String, VecDeque<i64>>,
    /// Results waiting for their chat to be free: (chat, update).
    held: Vec<(String, Update)>,
}

impl Rooms {
    /// Whether `chat` may hand off another task at `now` (at most [`MAX_HANDOFFS_PER_HOUR`]
    /// in any hour).
    fn may_send(&mut self, chat: &str, now: i64) -> Result<(), String> {
        // Chats that handed nothing off in the last hour are forgotten (each wake's work chat
        // is a new one).
        self.sent.retain(|_, times| {
            while times.front().is_some_and(|t| now.saturating_sub(*t) >= HOUR_MS) {
                times.pop_front();
            }
            !times.is_empty()
        });
        let times = self.sent.entry(chat.to_owned()).or_default();
        if times.len() >= MAX_HANDOFFS_PER_HOUR {
            return Err(format!("this chat already handed off {MAX_HANDOFFS_PER_HOUR} tasks in the last hour; do it yourself or wait"));
        }
        Ok(())
    }

    fn sent_now(&mut self, chat: &str, now: i64) {
        self.sent.entry(chat.to_owned()).or_default().push_back(now);
    }

    fn remember(&mut self, wake: u64, h: HandOff) {
        // A wake that never ran (its companion paused, over its budget) leaves its hand-off:
        // the oldest go once there are many.
        while self.handoffs.len() >= MAX_OPEN_HANDOFFS {
            let Some(oldest) = self.handoffs.iter().min_by_key(|(_, h)| h.at).map(|(w, _)| *w) else { break };
            self.handoffs.remove(&oldest);
        }
        self.handoffs.insert(wake, h);
    }

    /// For tests: the hand-offs `chat` made at these times.
    #[cfg(test)]
    pub(crate) fn seed_sent(&mut self, chat: &str, times: &[i64]) {
        self.sent.insert(chat.to_owned(), times.iter().copied().collect());
    }
}

// ---- rooms ----------------------------------------------------------------------------------

/// The room whose chat `chat` is.
fn room_of<'a>(e: &'a Engine, chat: &str) -> Option<&'a Room> {
    e.companions.list.rooms.iter().find(|r| r.chat.as_deref() == Some(chat))
}

/// Whether `chat` is a room's.
pub(crate) fn is_room_chat(e: &Engine, chat: &str) -> bool {
    room_of(e, chat).is_some()
}

/// A companion's name (its id if it's gone).
fn name_of(e: &Engine, id: &str) -> String {
    e.companion(id).map_or_else(|| id.to_owned(), |c| c.name.clone())
}

/// `ClientMsg::SaveRoom`: check and save a room. A new one (no id, or one that isn't there)
/// gets an id and its chat; an existing one keeps its chat (made again if it was deleted),
/// renamed with it.
pub(crate) fn save_room(e: &mut Engine, room: Room) -> Result<Room, String> {
    let known: Vec<String> = e.companions.list.companions.iter().map(|c| c.id.clone()).collect();
    let known: Vec<&str> = known.iter().map(String::as_str).collect();
    let mut room = room.validated(&known)?;
    if room.members.is_empty() {
        return Err(format!("a {} needs at least one {}", words::ROOM, words::ONE));
    }
    let existing = (!room.id.is_empty()).then(|| e.companions.list.room(&room.id).cloned()).flatten();
    match &existing {
        None => {
            if e.companions.list.rooms.len() >= MAX_ROOMS {
                return Err(format!("byob keeps at most {MAX_ROOMS} {}s", words::ROOM));
            }
            let taken = |id: &str| e.companions.list.room(id).is_some();
            room.id = companion::new_id(&room.name, words::ROOM, taken);
            room.created_at = e.now_ms();
            room.chat = None;
        }
        Some(old) => {
            room.created_at = old.created_at;
            room.chat.clone_from(&old.chat);
        }
    }
    if e.companions.list.rooms.iter().any(|r| r.id != room.id && r.name.eq_ignore_ascii_case(&room.name)) {
        return Err(format!("there's already a {} called {:?}", words::ROOM, room.name));
    }
    let chat_there = room.chat.as_deref().is_some_and(|c| e.store.chat(c).ok().flatten().is_some());
    if !chat_there {
        room.chat = Some(make_room_chat(e, &room)?);
    } else if let Some(chat) = room.chat.clone().filter(|_| existing.as_ref().is_some_and(|o| o.name != room.name))
        && e.store.rename_chat(&chat, &room.name).is_ok()
    {
        e.chat_changed(&chat);
    }
    match e.companions.list.rooms.iter_mut().find(|r| r.id == room.id) {
        Some(slot) => *slot = room.clone(),
        None => e.companions.list.rooms.push(room.clone()),
    }
    e.companions.list.save().map_err(|err| format!("couldn't save the {}: {err}", words::ROOM))?;
    e.broadcast_companions();
    Ok(room)
}

/// Make room `room`'s chat: origin `room:<id>`, in a folder of its own, titled with its name.
fn make_room_chat(e: &mut Engine, room: &Room) -> Result<String, String> {
    let chat = crate::chats::new_chat_id();
    let folder = e.unattached_folder(&chat).map_err(|err| format!("couldn't make the {}'s folder: {err}", words::ROOM))?;
    let row = e.store.create_chat(&chat, &room.name, &folder).map_err(|err| format!("couldn't make the {}'s chat: {err}", words::ROOM))?;
    if let Err(err) = e.store.set_chat_origin(&chat, Some(&origin::room(&room.id))) {
        log::warn!("room {}: couldn't mark its chat: {err}", room.id);
    }
    e.live.insert(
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
    e.chat_changed(&chat);
    e.refresh_folder_stats();
    Ok(chat)
}

/// `ClientMsg::DeleteRoom`: the room goes for good, with its chat and what waited to go there
/// (companions still to answer, hand-off results not posted yet). Refused while a reply runs
/// in it.
pub(crate) fn delete_room(e: &mut Engine, id: &str) -> Result<(), String> {
    let room = e.companions.list.room(id).cloned().ok_or_else(|| format!("there's no {} {id:?}", words::ROOM))?;
    if room.chat.as_deref().is_some_and(|c| e.chat_busy(c)) {
        return Err(format!("a reply is running in the {}; stop it first", words::ROOM));
    }
    e.companions.list.rooms.retain(|r| r.id != id);
    e.companions.list.save().map_err(|err| format!("couldn't delete the {}: {err}", words::ROOM))?;
    if let Some(chat) = room.chat.as_deref() {
        forget_chat(e, chat);
        if e.store.chat(chat).ok().flatten().is_some()
            && let Err(err) = e.remove_chat(chat)
        {
            log::warn!("room {id}: couldn't delete its chat: {err}");
        }
        e.refresh_folder_stats();
        e.broadcast_workspaces();
    }
    e.broadcast_companions();
    Ok(())
}

/// What rooms keep for `chat` goes: companions still to answer there, results held for it, and
/// hand-offs from it no longer report back.
fn forget_chat(e: &mut Engine, chat: &str) {
    let r = &mut e.companions.rooms;
    r.pending.remove(chat);
    r.held.retain(|(c, _)| c != chat);
    r.sent.remove(chat);
    for h in r.handoffs.values_mut().filter(|h| h.origin_chat == chat) {
        h.report_back = false;
    }
}

/// Companion `gone` was deleted: rooms left with no member go too (a room needs one).
pub(crate) fn companion_deleted(e: &mut Engine, gone: &str) {
    let empty: Vec<String> = e.companions.list.rooms.iter().filter(|r| r.members.iter().all(|m| m == gone)).map(|r| r.id.clone()).collect();
    for id in empty {
        if let Some(chat) = e.companions.list.room(&id).and_then(|r| r.chat.clone()) {
            e.stop_chat(&chat);
            // A reply still running there: the room goes, its chat stays as an ordinary one.
            if e.chat_busy(&chat) {
                forget_chat(e, &chat);
                e.companions.list.rooms.retain(|r| r.id != id);
                if e.store.set_chat_origin(&chat, None).is_ok() {
                    e.chat_changed(&chat);
                }
                continue;
            }
        }
        if let Err(err) = delete_room(e, &id) {
            log::warn!("room {id}: couldn't delete it with its last member: {err}");
        }
    }
}

/// The companions `text` @mentions among `members` (ids, with their names), in the order
/// they come, each once: `@Name` (any case), not inside a word or an email address, the
/// whole name (the longest that fits where two start alike).
fn mentions(text: &str, members: &[(String, String)]) -> Vec<String> {
    let lower = text.to_lowercase();
    let mut found: Vec<(usize, usize, String)> = Vec::new();
    for (id, name) in members {
        let want = format!("@{}", name.to_lowercase());
        if want.len() < 2 {
            continue;
        }
        let mut from = 0;
        while let Some(at) = lower.get(from..).and_then(|rest| rest.find(&want)).map(|i| i.saturating_add(from)) {
            let end = at.saturating_add(want.len());
            let before_ok = lower.get(..at).and_then(|s| s.chars().next_back()).is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != '.');
            let after_ok = lower.get(end..).and_then(|s| s.chars().next()).is_none_or(|c| !c.is_alphanumeric() && c != '_');
            if before_ok && after_ok {
                found.push((at, want.len(), id.clone()));
            }
            from = end;
        }
    }
    // By where they come; at one place the longest name.
    found.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut out: Vec<String> = Vec::new();
    let mut last_at = None;
    for (at, _, id) in found {
        if last_at == Some(at) {
            continue;
        }
        last_at = Some(at);
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Which companion answers `text` typed in `chat`, if `chat` is a room's: the first it
/// @mentions, else the room's lead, else its first member. The others it mentions (up to
/// [`MAX_SPEAKERS`] in all) answer after it, in turn.
pub(crate) fn route(e: &mut Engine, chat: &str, text: &str) -> Option<String> {
    if let Some((c, actor, _)) = &e.companions.rooms.starting
        && c == chat
    {
        return Some(actor.clone());
    }
    let room = room_of(e, chat)?.clone();
    let members: Vec<(String, String)> = room.members.iter().filter_map(|m| e.companion(m).map(|c| (c.id.clone(), c.name.clone()))).collect();
    if members.is_empty() {
        return None;
    }
    let mut said = mentions(text, &members);
    said.truncate(MAX_SPEAKERS);
    let first = match said.first() {
        Some(f) => f.clone(),
        None => room.lead.clone().filter(|l| members.iter().any(|(id, _)| id == l)).or_else(|| members.first().map(|(id, _)| id.clone()))?,
    };
    let rest: VecDeque<String> = said.into_iter().skip(1).collect();
    if rest.is_empty() {
        e.companions.rooms.pending.remove(chat);
    } else {
        e.companions.rooms.pending.insert(chat.to_owned(), rest);
    }
    Some(first)
}

/// The hidden note of a room turn being started in `chat` (see [`room_turn`]), which the
/// model gets in place of a message from the user.
pub(crate) fn turn_note(e: &Engine, chat: &str) -> Option<String> {
    e.companions.rooms.starting.as_ref().filter(|(c, _, _)| c == chat).map(|(_, _, note)| note.clone())
}

/// Companion `actor`'s turn in room chat `chat` with no new message from the user: it
/// answers the user's last message, after whoever answered before it. Attended (the user
/// asked). Returns the reply's entry id.
pub(crate) fn room_turn(e: &mut Engine, chat: &str, actor: &str) -> Result<u64, String> {
    let room = room_of(e, chat).ok_or_else(|| format!("that chat isn't a {}'s", words::ROOM))?;
    if !room.members.iter().any(|m| m == actor) {
        return Err(format!("{actor:?} isn't in the {} {:?}", words::ROOM, room.name));
    }
    let name = e.companion(actor).map(|c| c.name.clone()).ok_or_else(|| format!("there's no {} {actor:?}", words::ONE))?;
    if e.chat_busy(chat) {
        return Err("a reply is running in that chat".into());
    }
    let note = format!("[It's your turn, {name}: answer the user's last message in the {}.]", words::ROOM);
    e.companions.rooms.starting = Some((chat.to_owned(), actor.to_owned(), note));
    let started = e.begin_turn_with(chat, String::new(), Vec::new(), None);
    e.companions.rooms.starting = None;
    started
}

/// Shape the request history of companion `actor`'s turn in `chat` (built from its entries,
/// `ids[i]` the entry of `msgs[i]`): replies of other companions become user messages
/// `[Ada]: …` (with the tools they used, in words), and what then stands next to a message
/// of the same role joins it, so roles still alternate. Chats where only `actor` (or byob)
/// spoke are left as they are.
pub(crate) fn shape_history(e: &Engine, chat: &str, actor: &str, msgs: &mut Vec<byob_llm::ChatMessage>, ids: &mut Vec<u64>) {
    let Some(live) = e.live.get(chat) else { return };
    if ids.len() != msgs.len() {
        return;
    }
    let mut changed = false;
    for (m, id) in msgs.iter_mut().zip(ids.iter()) {
        if *id == 0 || m.role != "assistant" {
            continue;
        }
        let Some(entry) = live.entries.iter().find(|x| x.id == *id && x.role == EntryRole::Assistant) else { continue };
        let Some(other) = entry.actor.as_deref().filter(|a| *a != actor) else { continue };
        let mut text = m.content.clone().unwrap_or_default();
        let titles: Vec<&str> = entry.steps.iter().map(|s| s.title.as_str()).filter(|t| !t.is_empty()).take(8).collect();
        if !titles.is_empty() && !text.contains("(Tools used:") {
            text = format!("{}\n(Tools {} used: {})", text.trim_end(), name_of(e, other), titles.join("; "));
        }
        *m = byob_llm::ChatMessage::user(format!("[{}]: {}", name_of(e, other), text.trim()));
        changed = true;
    }
    if changed {
        join_neighbors(msgs, ids);
    }
}

/// Stand-ins that kept roles alternating (`ids[i]` 0) are in the way once other companions'
/// replies are user messages: they go, and neighbors of the same role join instead (`ids`
/// kept aligned, a joined message counting as its later entry).
fn join_neighbors(msgs: &mut Vec<byob_llm::ChatMessage>, ids: &mut Vec<u64>) {
    let stand_in =
        |m: &byob_llm::ChatMessage| matches!(m.content.as_deref(), Some(crate::compact::NO_REPLY | crate::compact::NO_MESSAGE)) && m.tool_calls.is_empty();
    let mut i = 1;
    while i < msgs.len() {
        if ids.get(i) == Some(&0) && msgs.get(i).is_some_and(stand_in) {
            msgs.remove(i);
            ids.remove(i);
            continue;
        }
        let joinable = |m: &byob_llm::ChatMessage| m.role != "system" && m.role != "tool" && m.tool_calls.is_empty() && m.tool_call_id.is_none();
        let join = i >= 2 && msgs[i - 1].role == msgs[i].role && joinable(&msgs[i - 1]) && joinable(&msgs[i]);
        if join {
            let next = msgs.remove(i);
            // The joined message holds both entries: the later one is where it ends (what a
            // compaction covering it goes through).
            let next_id = ids.remove(i);
            if let Some(prev_id) = ids.get_mut(i - 1) {
                *prev_id = (*prev_id).max(next_id);
            }
            let prev = &mut msgs[i - 1];
            let a = prev.content.take().unwrap_or_default();
            let b = next.content.unwrap_or_default();
            prev.content = Some(match (a.trim().is_empty(), b.trim().is_empty()) {
                (true, _) => b,
                (_, true) => a,
                _ => format!("{}\n\n{}", a.trim_end(), b.trim_start()),
            });
            prev.images.extend(next.images);
            continue;
        }
        i += 1;
    }
}

/// More for companion `actor`'s persona in `chat`: who else is in the room.
pub(crate) fn persona_extra(e: &Engine, chat: &str, actor: &str) -> Option<String> {
    let room = room_of(e, chat)?;
    let me = e.companion(actor)?;
    let others: Vec<String> = room
        .members
        .iter()
        .filter(|m| *m != actor)
        .filter_map(|m| e.companion(m))
        .map(|c| {
            let first = c.about.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
            if first.is_empty() { c.name.clone() } else { format!("{} - {}", c.name, cut(first, 120)) }
        })
        .collect();
    let with = if others.is_empty() { "the user".to_owned() } else { format!("{} and the user", others.join("; ")) };
    Some(format!(
        "## The {room_word} {room}\nYou're in the {room_word} {room} with {with}. Answer as {name}; leave others' tasks to them or hand them off with `{HAND_OFF}`. What the others said reaches you as user messages starting with their name in brackets, like [Name]: ….",
        room_word = words::ROOM,
        room = room.name,
        name = me.name,
    ))
}

/// Tools companion `actor`'s turns in `chat` get: `hand_off`, while there's another companion
/// to hand to (in a room, another member).
pub(crate) fn actor_tools(e: &mut Engine, actor: &str, chat: &str) -> Vec<Arc<dyn byob_tools::Tool>> {
    let others = match room_of(e, chat) {
        Some(r) => r.members.iter().any(|m| m != actor && e.companion(m).is_some()),
        None => e.companions.list.companions.iter().any(|c| c.id != actor),
    };
    if others { vec![Arc::new(HandOffTool { inbox: e.inbox.clone() })] } else { Vec::new() }
}

/// Who handed the task turn `entry` works on (a companion's id), if it's a hand-off.
pub(crate) fn handed_by(e: &Engine, entry: u64) -> Option<String> {
    let wake = e.actor_of_turn(entry)?.wake?;
    e.companions.rooms.handoffs.get(&wake).map(|h| h.from.clone())
}

/// A companion's turn ended: a hand-off's result goes back where it came from, results held
/// for a busy chat go out, and in a room the next companion mentioned answers.
pub(crate) fn on_turn_finished(e: &mut Engine, outcome: &WakeOutcome) {
    if let Some(h) = outcome.wake.and_then(|w| e.companions.rooms.handoffs.remove(&w)) {
        handed_back(e, &h, outcome);
    }
    post_held(e);
    let chat = outcome.chat.as_str();
    if room_of(e, chat).is_none() {
        e.companions.rooms.pending.remove(chat);
        return;
    }
    // Stopped or failed: the others don't go on.
    if matches!(outcome.status, WakeStatus::Stopped | WakeStatus::Failed(_) | WakeStatus::TooLong) {
        e.companions.rooms.pending.remove(chat);
        return;
    }
    // Busy (a queued message started): the next speaker waits for that turn's end.
    while !e.chat_busy(chat) {
        let Some(next) = e.companions.rooms.pending.get_mut(chat).and_then(VecDeque::pop_front) else {
            e.companions.rooms.pending.remove(chat);
            return;
        };
        match room_turn(e, chat, &next) {
            Ok(_) => return,
            Err(err) => log::warn!("room chat {chat}: {next} couldn't take its turn: {err}"),
        }
    }
}

/// The engine's tick: hand-offs whose wake will never run are answered, and results held for
/// a chat that was busy go out once it's free.
pub(crate) fn tick(e: &mut Engine) {
    if !e.companions.rooms.handoffs.is_empty() {
        lost_handoffs(e);
    }
    if !e.companions.rooms.held.is_empty() {
        post_held(e);
    }
}

/// Hand-offs whose wake neither waits nor runs (dropped from the queue: its companion was
/// paused, deleted or over its budget; or it couldn't start) say so where they came from,
/// which was told the result would come.
fn lost_handoffs(e: &mut Engine) {
    let lost: Vec<u64> = e
        .companions
        .rooms
        .handoffs
        .keys()
        .copied()
        .filter(|w| !e.companions.wakes.is_queued(*w) && !e.turns.values().any(|t| t.actor.as_ref().is_some_and(|a| a.wake == Some(*w))))
        .collect();
    for w in lost {
        let Some(h) = e.companions.rooms.handoffs.remove(&w) else { continue };
        let why = match e.companion(&h.to) {
            None => format!("the {} was deleted", words::ONE),
            Some(c) if !c.awake => format!("{} is paused", c.name),
            Some(c) => format!("{} couldn't start on it (its wakes for the day may be used up); see its activity", c.name),
        };
        let cause = WakeCause::HandOff { from: name_of(e, &h.from), origin_chat: h.origin_chat.clone(), depth: h.depth };
        let outcome = WakeOutcome {
            companion: h.to.clone(),
            chat: String::new(),
            entry: 0,
            wake: Some(w),
            cause,
            status: WakeStatus::Skipped(why),
            answer: String::new(),
            report: None,
        };
        handed_back(e, &h, &outcome);
    }
}

/// Hand-off `h` ended with `outcome`: its result goes back to where it came from.
fn handed_back(e: &mut Engine, h: &HandOff, outcome: &WakeOutcome) {
    if !h.report_back {
        return;
    }
    // A target deleted meanwhile: the result is posted as nobody's.
    let target = e.companion(&h.to).is_some();
    let name = name_of(e, &h.to);
    let task = h.task.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let task = cut(task, 80);
    let (title, body) = match &outcome.status {
        WakeStatus::Failed(err) => (format!("{name} couldn't finish: {task}"), cut(err, MAX_RESULT_CHARS)),
        WakeStatus::Stopped => (format!("{name} was stopped: {task}"), String::new()),
        WakeStatus::TooLong => (format!("{name} ran too long: {task}"), super::wake::RAN_TOO_LONG.to_owned()),
        WakeStatus::Skipped(why) => (format!("{name} didn't get to it: {task}"), why.clone()),
        WakeStatus::Reported | WakeStatus::Quiet => {
            let mut body = outcome.answer.trim().to_owned();
            if let Some(r) = &outcome.report
                && !body.contains(r.body.trim())
            {
                let report = byob_protocol::companions::update_text(&r.title, &r.body, None);
                body = if body.is_empty() { report } else { format!("{report}\n\n{body}") };
            }
            (format!("{name} finished: {task}"), cut(&body, MAX_RESULT_CHARS))
        }
    };
    let link = Some(outcome.chat.clone()).filter(|c| !c.is_empty());
    let update = Update { actor: target.then(|| h.to.clone()), kind: "handoff".into(), title: title.clone(), body: body.clone(), link };
    post_or_hold(e, &h.origin_chat, update);
    if e.companion(&h.from).is_some() {
        let at = e.now_ms();
        let item = ActivityItem { at, kind: "handed_back".into(), title: title.clone(), chat: Some(h.origin_chat.clone()), ..ActivityItem::default() };
        e.activity(&h.from, item);
    }
    if target {
        e.companion_event(&h.to, CompanionEventKind::HandedOff, Some(&h.origin_chat), title, body, None);
    }
}

/// Post `update` to `chat` now, or once it's free.
fn post_or_hold(e: &mut Engine, chat: &str, update: Update) {
    if e.chat_busy(chat) {
        if e.companions.rooms.held.len() >= MAX_HELD_POSTS {
            e.companions.rooms.held.remove(0);
        }
        e.companions.rooms.held.push((chat.to_owned(), update));
        return;
    }
    if let Err(err) = e.post_update(chat, update) {
        log::warn!("couldn't post a hand-off's result to {chat}: {err}");
    }
}

/// Post the held results whose chats are free now.
fn post_held(e: &mut Engine) {
    let held = std::mem::take(&mut e.companions.rooms.held);
    for (chat, update) in held {
        post_or_hold(e, &chat, update);
    }
}

// ---- hand-offs ------------------------------------------------------------------------------

/// `hand_off` from the companion turn running in `chat`: wake companion `to` (a name or an
/// id) with `task` in a work chat of its own. Refused to itself, to one that isn't there,
/// deeper than [`MAX_HANDOFF_DEPTH`], and past [`MAX_HANDOFFS_PER_HOUR`] from one chat.
pub(crate) fn hand_off(e: &mut Engine, chat: Option<&str>, to: &str, task: &str, report_back: bool) -> Result<String, String> {
    let chat = chat.ok_or("hand_off works in a companion's turn")?;
    let actor = e.turns.values().find(|t| t.chat == chat).and_then(|t| t.actor.clone()).ok_or_else(|| format!("hand_off works in a {}'s turn", words::ONE))?;
    let from = actor.companion.clone();
    let from_name = name_of(e, &from);
    let want = to.trim().trim_start_matches('@').trim();
    // In a room, only to its other members.
    let members = room_of(e, chat).map(|r| r.members.clone());
    let may_take = |id: &str| id != from && members.as_ref().is_none_or(|m| m.iter().any(|x| x == id));
    let target = e
        .companions
        .list
        .companions
        .iter()
        .filter(|c| c.id == from || may_take(&c.id))
        .find(|c| c.id == want || c.name.eq_ignore_ascii_case(want))
        .map(|c| (c.id.clone(), c.name.clone()));
    let Some((target, target_name)) = target else {
        let others: Vec<String> = e.companions.list.companions.iter().filter(|c| may_take(&c.id)).map(|c| c.name.clone()).collect();
        let place = if members.is_some() { format!(" in this {}", words::ROOM) } else { String::new() };
        if others.is_empty() {
            return Err(format!("there's no {} called {:?}{place}, and nobody else to hand tasks to", words::ONE, cut(want, 60)));
        }
        return Err(format!("there's no {} called {:?}{place}; you can hand tasks to: {}", words::ONE, cut(want, 60), others.join(", ")));
    };
    if target == from {
        return Err("you can't hand a task to yourself: do it, or hand it to someone else".into());
    }
    let depth = actor.wake.and_then(|w| e.companions.rooms.handoffs.get(&w)).map_or(0, |h| h.depth).saturating_add(1);
    if depth > MAX_HANDOFF_DEPTH {
        return Err(format!(
            "this task was already handed on {} times; hand-offs go at most {MAX_HANDOFF_DEPTH} deep, so do it yourself or say what's missing",
            depth.saturating_sub(1)
        ));
    }
    let task = task.trim();
    if task.is_empty() {
        return Err("say what the task is".into());
    }
    if task.chars().count() > MAX_TASK_CHARS {
        return Err(format!("a task is at most {MAX_TASK_CHARS} characters"));
    }
    let now = e.now_ms();
    e.companions.rooms.may_send(chat, now)?;
    let mut wake = Wake::new(WakeCause::HandOff { from: from_name.clone(), origin_chat: chat.to_owned(), depth }, WakeChat::NewRun);
    wake.text = task_message(&from_name, task, report_back);
    // A task can't do more than the one who handed it may do on its own: the stricter of the
    // two companions' rules (and, see `Engine::gate`, never the taker's "Always" grants).
    wake.cap = e.companion(&from).map(|c| {
        let eff = e.chat_settings(Some(chat), None).effective;
        e.companion_policy(c, super::Attendance::Unattended, &eff)
    });
    let ticket = e.wake_companion(&target, wake)?;
    e.companions.rooms.sent_now(chat, now);
    e.companions.rooms.remember(
        ticket.wake,
        HandOff { from: from.clone(), to: target.clone(), origin_chat: chat.to_owned(), task: task.to_owned(), report_back, depth, at: now },
    );
    e.activity(
        &from,
        ActivityItem {
            at: now,
            kind: "handed_off".into(),
            title: format!("Handed a task to {target_name}"),
            body: cut(task, 300),
            chat: Some(chat.to_owned()),
            ..ActivityItem::default()
        },
    );
    let when = if ticket.chat.is_empty() { " (it starts as soon as it's free)" } else { "" };
    Ok(if report_back {
        format!("Handed to {target_name}{when}; the result will be posted here. Don't wait for it: go on with what's yours.")
    } else {
        format!("Handed to {target_name}{when}.")
    })
}

/// The message a hand-off's wake starts with: who it's from, and the task fenced (it's
/// another model's words).
fn task_message(from: &str, task: &str, report_back: bool) -> String {
    let longest = task.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.saturating_add(1).max(3));
    let back = if report_back { format!("\n\nWhen you're done, end with what you found or did: it goes back to {from}.") } else { String::new() };
    format!("Task from {from}:\n\n{fence}\n{task}\n{fence}{back}")
}

/// `hand_off`: give a task to another companion. Reading only (what the other one does
/// gates as its own unattended work).
pub struct HandOffTool {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for HandOffTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: HAND_OFF.into(),
            description: format!(
                "Hand a task to another {one} (by name): it works on it by itself in a chat of its own, and with report_back its result is posted back here when it's done. Use it for what's the other {one}'s to do; don't wait for it.",
                one = words::ONE
            ),
            parameters: json!({
                "type": "object",
                "properties": {
                    "to": {"type": "string", "description": format!("The other {}'s name.", words::ONE)},
                    "task": {"type": "string", "description": "What to do, with everything it needs to know (it doesn't see this chat); at most 4000 characters."},
                    "report_back": {"type": "boolean", "description": "Post its result back here when it's done (default true)."}
                },
                "required": ["to", "task"]
            }),
        }
    }

    fn title(&self, args: &Value) -> String {
        format!("Handed a task to {}", args.get("to").and_then(Value::as_str).map_or("?", str::trim))
    }

    fn pending_title(&self, args: &Value) -> String {
        format!("Hand a task to {}", args.get("to").and_then(Value::as_str).map_or("?", str::trim))
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Read
    }

    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        let Some(to) = args.get("to").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return ToolOutput::err(format!("say who to hand it to (another {}'s name)", words::ONE));
        };
        let Some(task) = args.get("task").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()) else {
            return ToolOutput::err("say what the task is");
        };
        if task.chars().count() > MAX_TASK_CHARS {
            return ToolOutput::err(format!("a task is at most {MAX_TASK_CHARS} characters"));
        }
        let report_back = args.get("report_back").and_then(Value::as_bool).unwrap_or(true);
        let op = Op::HandOff { to: to.to_owned(), task: task.to_owned(), report_back };
        match super::tools::request(&self.inbox, ctx.chat(), op, ctx.cancel_flag()) {
            Ok(t) => ToolOutput::ok(t),
            Err(err) => ToolOutput::err(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn members() -> Vec<(String, String)> {
        [("ada", "Ada"), ("wren", "Wren"), ("ada-b", "Ada B"), ("robin", "Robin")].iter().map(|(i, n)| ((*i).to_owned(), (*n).to_owned())).collect()
    }

    #[test]
    fn mentions_are_whole_names_in_order_once() {
        let m = members();
        assert_eq!(mentions("@wren and @ADA, what now?", &m), ["wren", "ada"]);
        assert_eq!(mentions("hey @Ada B please", &m), ["ada-b"], "the longest name where two start alike");
        assert_eq!(mentions("@Adam? mail ada@wren.org", &m), Vec::<String>::new(), "not inside a word or an address");
        assert_eq!(mentions("@wren @wren @robin", &m), ["wren", "robin"]);
        assert!(mentions("nobody here", &m).is_empty());
    }

    #[test]
    fn a_chat_hands_off_at_most_ten_tasks_an_hour() {
        let mut r = Rooms::default();
        for i in 0..10 {
            assert!(r.may_send("c", i).is_ok());
            r.sent_now("c", i);
        }
        let refused = r.may_send("c", 10).unwrap_err();
        assert!(refused.contains("10 tasks in the last hour"), "{refused}");
        assert!(r.may_send("other", 10).is_ok(), "per chat");
        assert!(r.may_send("c", HOUR_MS).is_ok(), "an hour after the first, one more");
        assert!(r.may_send("other", 3 * HOUR_MS).is_ok());
        assert!(!r.sent.contains_key("c"), "chats quiet for an hour are forgotten");
    }

    /// Regression: a joined message kept the id of its first entry, so a compaction whose
    /// split fell after it recorded it covered only up to that one, and the later entry it
    /// had summarized came again after the summary.
    #[test]
    fn a_joined_message_counts_as_its_later_entry() {
        use byob_llm::ChatMessage;
        let mut msgs = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("@wren and @ada what now?"),
            ChatMessage::user("[Wren]: The club meets Saturday."),
            ChatMessage::assistant(crate::compact::NO_REPLY),
            ChatMessage::user("[Ada]: Weed on Friday."),
            ChatMessage::assistant("Fine."),
            ChatMessage::user("next"),
        ];
        let mut ids = vec![0, 5, 6, 0, 7, 8, 0];
        join_neighbors(&mut msgs, &mut ids);
        let roles: Vec<&str> = msgs.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["system", "user", "assistant", "user"]);
        assert_eq!(ids, [0, 7, 8, 0], "the joined user message ends at entry 7");
        assert_eq!(msgs[1].content.as_deref(), Some("@wren and @ada what now?\n\n[Wren]: The club meets Saturday.\n\n[Ada]: Weed on Friday."));
    }

    #[test]
    fn the_task_is_fenced_past_its_own_backticks() {
        let t = task_message("Ada", "Run ```rm``` here", true);
        assert!(t.starts_with("Task from Ada:\n\n````\nRun ```rm``` here\n````"), "{t}");
        assert!(t.ends_with("it goes back to Ada."), "{t}");
        assert!(!task_message("Ada", "x", false).contains("goes back"));
    }
}
