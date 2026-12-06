//! Companions: named helpers that keep working toward goals you give them while byob runs
//! (see `byob_types::companion`). The engine keeps them (cap `companions`); this keeps what it
//! last said, what waits for you, what it found for you, which reports you haven't seen, and
//! the Companions page's state: the list (what needs you, a card each, rooms), a companion's
//! page (what it's doing now, then Overview: what needs you, what it found, what it does next
//! and everything it did; Goals, Watches, What it has learned, Settings), the New flow and the
//! room form.
//!
//! Every user-visible noun comes from [`words`], so renaming the feature is one edit.

pub mod activity;
pub mod avatar;
pub mod chat;
pub mod new;
pub mod page;
pub mod rooms;
pub mod settings;

use std::collections::{BTreeMap, BTreeSet};

use byob_protocol::companions::{ActivityItem, AgendaStatus, CompanionEventKind, CompanionStatus, CompanionView, Look, RoomView, words};
use byob_protocol::{ClientMsg, ServerMsg};
use byob_types::origin::Origin;

/// What the page shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum View {
    #[default]
    List,
    /// A companion's page, by id.
    Companion(String),
    /// The New flow.
    New,
    /// A room's form: an existing room by id, or a new one (`None`).
    Room(Option<String>),
}

/// A companion page's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    /// What needs you, what it found, what it does next, and (folded) everything it did.
    #[default]
    Overview,
    Goals,
    Watches,
    Learned,
    Settings,
}

impl Tab {
    pub const ALL: [(Tab, &'static str); 5] =
        [(Tab::Overview, "Overview"), (Tab::Goals, "Goals"), (Tab::Watches, "Watches"), (Tab::Learned, "What it has learned"), (Tab::Settings, "Settings")];

    /// Its name where room is short (a phone).
    pub fn short_name(self) -> &'static str {
        match self {
            Tab::Learned => "Learned",
            _ => Self::ALL.iter().find(|(t, _)| *t == self).map_or("", |(_, n)| *n),
        }
    }

    /// A tab by its short name (`overview`, `goals`, `watches`, `learned`, `settings`; and
    /// `history`: Overview with everything it did unfolded), for `companion:<id>:<tab>`.
    pub fn named(name: &str) -> Option<(Tab, bool)> {
        Some(match name {
            "overview" => (Tab::Overview, false),
            "history" => (Tab::Overview, true),
            "goals" => (Tab::Goals, false),
            "watches" => (Tab::Watches, false),
            "learned" => (Tab::Learned, false),
            "settings" => (Tab::Settings, false),
            _ => return None,
        })
    }
}

/// What the page asks of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// Open a chat (an activity item's, a waiting step's).
    OpenChat(String),
    /// Talk: open its home chat.
    Talk(String),
    /// Back to the chat.
    Close,
    /// A watch's page (the routines editor).
    OpenRoutine(String),
    /// A new watch of this companion, in the routines editor.
    NewWatch(String),
    /// What it has learned: its home chat with the memory pane open.
    Learned(String),
}

/// A step of a companion's own work waiting for you (from `CompanionEvent` Waiting).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub companion: String,
    pub chat: Option<String>,
    pub step: Option<u64>,
    pub title: String,
    pub body: String,
}

/// A small card over the window: what a companion just did, with Open.
#[derive(Debug, Clone)]
pub struct Toast {
    pub companion: String,
    pub chat: Option<String>,
    pub text: String,
    pub waiting: bool,
    pub at: web_time::Instant,
}

/// How long a toast stays (one waiting for you stays longer).
const TOAST_FOR: std::time::Duration = std::time::Duration::from_secs(10);
const TOAST_WAITING_FOR: std::time::Duration = std::time::Duration::from_secs(30);

/// One companion in the sidebar's roster.
#[derive(Debug, Clone, PartialEq)]
pub struct RosterItem {
    pub id: String,
    pub name: String,
    pub look: Look,
    pub status: CompanionStatus,
    /// Waits for you, or did something you haven't seen.
    pub waiting: bool,
    pub unseen: bool,
}

/// Companions as the engine last listed them, and the page's state.
#[derive(Default)]
pub struct Companions {
    pub items: Vec<CompanionView>,
    pub rooms: Vec<RoomView>,
    /// The engine listed them at least once.
    pub listed: bool,
    /// Activity asked for, by companion (newest first), and whether older items may follow.
    activity: BTreeMap<String, Vec<ActivityItem>>,
    /// What each posted for you (newest first), as the engine last said (cap
    /// `companion_found`; without it, from its activity).
    found: BTreeMap<String, Vec<ActivityItem>>,
    /// The engine keeps what they found apart (cap `companion_found`; the app says).
    pub found_cap: bool,
    /// The engine counts open questions and takes "Not now" (cap `companion_questions`).
    pub questions_cap: bool,
    /// Companions whose found list was asked for since it last may have changed.
    found_asked: BTreeSet<String>,
    /// Questions it asked you that you set aside: (companion, when it asked).
    dismissed: BTreeSet<(String, i64)>,
    /// Everything it did, unfolded; the done part of its agenda, unfolded.
    pub history_open: bool,
    pub done_open: bool,
    more: BTreeMap<String, bool>,
    /// The `before` of the last activity request, by companion (paging appends).
    asked_before: BTreeMap<String, Option<i64>>,
    /// Steps waiting for you, as events said.
    pub waiting: Vec<Waiting>,
    /// Companions that did something you haven't seen.
    pub unseen: BTreeSet<String>,
    pub view: View,
    pub tab: Tab,
    /// The New flow's form.
    pub(crate) new: Option<new::Form>,
    /// The companion page's goals and settings, being changed.
    pub(crate) draft: Option<settings::Draft>,
    /// The room form.
    pub(crate) room: Option<rooms::RoomForm>,
    /// A new companion was saved: the ids before, and its name.
    creating: Option<(BTreeSet<String>, String)>,
    /// Just made: its page offers Check in now.
    pub offer_check_in: Option<String>,
    /// Delete asked about: id, name, keep its work chats, delete everything of it.
    confirm_delete: Option<(String, String, bool, bool)>,
    /// Delete room asked about: id, name.
    confirm_room_delete: Option<(String, String)>,
    pub toast: Option<Toast>,
    out: Vec<ClientMsg>,
}

impl Companions {
    /// Take in a companions message; false for others. Events also make a toast (`toasts`:
    /// for every kind, where the desktop shows no notifications; else only for waiting).
    pub fn apply(&mut self, msg: &ServerMsg, toasts: bool) -> bool {
        match msg {
            ServerMsg::Companions { items, rooms } => {
                // One that started or ended a reply may have asked you something, or had its
                // question answered (you wrote in its chat): what it found is asked again.
                for v in items {
                    let was = self.get(&v.companion.id).map(|o| (o.state.status, o.state.chat.clone()));
                    if was.is_some_and(|w| w != (v.state.status, v.state.chat.clone())) {
                        self.found_asked.remove(&v.companion.id);
                    }
                }
                self.items.clone_from(items);
                self.rooms.clone_from(rooms);
                self.listed = true;
                self.on_list();
            }
            ServerMsg::CompanionFound { companion, items } => {
                self.found.insert(companion.clone(), items.clone());
            }
            ServerMsg::CompanionActivity { companion, items } => {
                let paged = self.asked_before.get(companion).copied().flatten().is_some();
                let list = self.activity.entry(companion.clone()).or_default();
                if paged {
                    for i in items {
                        if !list.contains(i) {
                            list.push(i.clone());
                        }
                    }
                } else {
                    list.clone_from(items);
                }
                self.more.insert(companion.clone(), !items.is_empty() && items.len() >= byob_protocol::companions::MAX_ACTIVITY_ITEMS / 4);
            }
            ServerMsg::CompanionEvent { companion, name, chat, kind, title, body, step } => {
                let name = if name.is_empty() { self.name_of(companion) } else { name.clone() };
                let waiting = *kind == CompanionEventKind::Waiting;
                // It may have asked you something.
                self.found_asked.remove(companion);
                // A waiting event's title is "Wren is waiting for you"; the step it waits on
                // (what the inbox and the toast say) is its body.
                let step_title = if waiting && !body.trim().is_empty() { body.clone() } else { title.clone() };
                if waiting {
                    if !self.waiting.iter().any(|w| w.companion == *companion && w.step.is_some() && w.step == *step) {
                        self.waiting.push(Waiting {
                            companion: companion.clone(),
                            chat: chat.clone(),
                            step: *step,
                            title: step_title.clone(),
                            body: body.clone(),
                        });
                    }
                } else if matches!(
                    kind,
                    CompanionEventKind::Reported | CompanionEventKind::Message | CompanionEventKind::Failed | CompanionEventKind::HandedOff
                ) {
                    self.unseen.insert(companion.clone());
                }
                if waiting || toasts {
                    let text =
                        if step_title.is_empty() { format!("{name}: {}", crate::routines::short(body, 120)) } else { crate::routines::short(&step_title, 140) };
                    self.toast = Some(Toast { companion: companion.clone(), chat: chat.clone(), text, waiting, at: web_time::Instant::now() });
                }
                if self.view == View::Companion(companion.clone()) && self.tab == Tab::Overview {
                    // From the newest again (not merged in as an older page).
                    self.ask_activity(companion, None);
                }
            }
            _ => return false,
        }
        true
    }

    /// After a new list: a companion just made opens (offering Check in now); a waiting
    /// step its state no longer counts goes; the page in view follows the saved companion.
    fn on_list(&mut self) {
        let ids: BTreeSet<String> = self.items.iter().map(|v| v.companion.id.clone()).collect();
        // No more rows than the engine counts steps waiting: the newest stay (an answered
        // one goes even while another of the same companion still waits).
        let mut left: BTreeMap<String, u32> = self.items.iter().map(|v| (v.companion.id.clone(), v.state.waiting)).collect();
        let mut keep = vec![false; self.waiting.len()];
        for (i, w) in self.waiting.iter().enumerate().rev() {
            if let Some(n) = left.get_mut(&w.companion)
                && *n > 0
            {
                *n -= 1;
                if let Some(k) = keep.get_mut(i) {
                    *k = true;
                }
            }
        }
        let mut keep = keep.into_iter();
        self.waiting.retain(|_| keep.next().unwrap_or(false));
        self.unseen.retain(|id| ids.contains(id));
        if let Some((before, name)) = &self.creating
            && let Some(new) = self.items.iter().find(|v| !before.contains(&v.companion.id) && v.companion.name.eq_ignore_ascii_case(name))
        {
            let id = new.companion.id.clone();
            self.creating = None;
            self.new = None;
            self.offer_check_in = Some(id.clone());
            self.open(&id);
            return;
        }
        match &self.view {
            View::Companion(id) if !ids.contains(id) => self.show_list(),
            View::Companion(id) => {
                let id = id.clone();
                if let (Some(d), Some(v)) = (&mut self.draft, self.items.iter().find(|v| v.companion.id == id)) {
                    if !d.changed() || (d.sent && d.saved != v.companion) {
                        *d = settings::Draft::of(&v.companion);
                    } else if d.saved != v.companion {
                        // Changed meanwhile (paused, an "Always" grant, its progress): Save
                        // keeps that, and only what you changed.
                        d.rebase(&v.companion);
                    }
                }
            }
            View::Room(Some(id)) if !self.rooms.iter().any(|r| r.room.id == *id) => self.show_list(),
            _ => {}
        }
    }

    /// A companion by id.
    pub fn get(&self, id: &str) -> Option<&CompanionView> {
        self.items.iter().find(|v| v.companion.id == id)
    }

    /// A room by id.
    pub fn room(&self, id: &str) -> Option<&RoomView> {
        self.rooms.iter().find(|r| r.room.id == id)
    }

    fn name_of(&self, id: &str) -> String {
        self.get(id).map_or_else(|| id.to_owned(), |v| v.companion.name.clone())
    }

    /// The companion whose chat `origin` (a chat's) says, if it's one of theirs.
    pub fn of_origin(&self, origin: Option<&str>) -> Option<&CompanionView> {
        let id = Origin::parse(origin?).companion()?.to_owned();
        self.get(&id)
    }

    /// The room whose chat `origin` says.
    pub fn room_of_origin(&self, origin: Option<&str>) -> Option<&RoomView> {
        let id = Origin::parse(origin?).room()?.to_owned();
        self.room(&id)
    }

    /// Its activity, as last asked for (newest first).
    pub fn activity(&self, id: &str) -> &[ActivityItem] {
        self.activity.get(id).map_or(&[], Vec::as_slice)
    }

    /// Older activity may follow.
    pub fn more_activity(&self, id: &str) -> bool {
        self.more.get(id).copied().unwrap_or(false)
    }

    /// Ask for (more of) its activity.
    pub(crate) fn ask_activity(&mut self, id: &str, before: Option<i64>) {
        self.asked_before.insert(id.to_owned(), before);
        self.out.push(ClientMsg::ListCompanionActivity { id: id.to_owned(), before });
    }

    /// Show the list.
    pub fn show_list(&mut self) {
        self.view = View::List;
        self.draft = None;
        self.room = None;
    }

    /// Open companion `id`'s page (at Overview).
    pub fn open(&mut self, id: &str) {
        self.view = View::Companion(id.to_owned());
        self.tab = Tab::Overview;
        self.history_open = false;
        self.done_open = false;
        self.draft = self.get(id).map(|v| settings::Draft::of(&v.companion));
        self.unseen.remove(id);
        self.ask_activity(id, None);
        if self.found_cap {
            self.found_asked.insert(id.to_owned());
            self.out.push(ClientMsg::ListCompanionFound { id: id.to_owned() });
        }
    }

    /// What it posted for you, newest first: as the engine keeps it, or (an engine before
    /// `companion_found`) what its activity says it posted.
    pub fn found(&self, id: &str) -> Vec<ActivityItem> {
        if let Some(f) = self.found.get(id) {
            return f.clone();
        }
        self.activity(id)
            .iter()
            .filter_map(|i| {
                let kind = i.kind.strip_prefix("posted_").filter(|k| *k != "handoff")?;
                Some(ActivityItem { kind: kind.to_owned(), ..i.clone() })
            })
            .collect()
    }

    /// Questions it asked you lately (the last three days) that you haven't answered in its
    /// chat (the engine says) or set aside.
    pub fn questions(&self, id: &str, now_ms: i64) -> Vec<ActivityItem> {
        self.found(id).into_iter().filter(|i| byob_protocol::companions::open_question(i, now_ms) && !self.dismissed.contains(&(id.to_owned(), i.at))).collect()
    }

    /// Ask the engine what each companion found for you, where it wasn't asked yet or may
    /// have changed (a question it asked shows on the roster, the sidebar and its card, like
    /// an approval). The app calls this every frame.
    pub fn ask_found(&mut self) {
        if !self.found_cap || !self.listed {
            return;
        }
        let ids: Vec<String> = self.items.iter().map(|v| v.companion.id.clone()).filter(|id| !self.found_asked.contains(id)).collect();
        for id in ids {
            self.found_asked.insert(id.clone());
            self.out.push(ClientMsg::ListCompanionFound { id });
        }
    }

    /// A new connection to the engine (it may have restarted, or this tab reconnected):
    /// what each companion found is asked for again.
    pub fn reconnected(&mut self) {
        self.found_asked.clear();
    }

    /// Set a question aside (it stays in its chat).
    pub(crate) fn dismiss(&mut self, id: &str, at: i64) {
        self.dismissed.insert((id.to_owned(), at));
        // The engine keeps it too, so it no longer waits for you anywhere.
        if self.questions_cap {
            self.out.push(ClientMsg::DismissCompanionQuestion { companion: id.to_owned(), at });
        }
    }

    /// Answer step `step` it waits on, from its page (the row goes at once; the engine's
    /// list confirms it).
    pub(crate) fn answer(&mut self, step: u64, answer: byob_protocol::ApprovalAnswer) {
        // Its count goes down too, so no "a step waits" row stands in for it meanwhile.
        if let Some(id) = self.waiting.iter().find(|w| w.step == Some(step)).map(|w| w.companion.clone())
            && let Some(v) = self.items.iter_mut().find(|v| v.companion.id == id)
        {
            v.state.waiting = v.state.waiting.saturating_sub(1);
            if v.state.waiting == 0 && v.state.status == CompanionStatus::Waiting {
                v.state.status = CompanionStatus::Working;
            }
        }
        self.waiting.retain(|w| w.step != Some(step));
        self.out.push(ClientMsg::Approve { step, answer });
    }

    /// The New flow.
    pub fn start_new(&mut self) {
        self.view = View::New;
        self.new = Some(new::Form::default());
    }

    /// The room form: room `id`'s, or a new one.
    pub fn open_room(&mut self, id: Option<&str>) {
        self.room = Some(match id.and_then(|i| self.room(i)) {
            Some(r) => rooms::RoomForm::of(&r.room),
            None => rooms::RoomForm::default(),
        });
        self.view = View::Room(id.map(str::to_owned));
    }

    /// Save a companion: an empty id makes a new one (opened once listed). `check_in`: its
    /// check-in time, which the engine puts on its Check-in watch.
    pub(crate) fn save(&mut self, mut companion: byob_protocol::companions::Companion, check_in: Option<(u32, u32)>) {
        if companion.id.is_empty() {
            let name = companion.name.split_whitespace().collect::<Vec<_>>().join(" ");
            self.creating = Some((self.items.iter().map(|v| v.companion.id.clone()).collect(), name));
        }
        if let Some((h, m)) = check_in {
            companion.extra.insert(byob_protocol::companions::CHECK_IN_FIELD.into(), format!("{h:02}:{m:02}").into());
        }
        self.out.push(ClientMsg::SaveCompanion { companion });
    }

    /// Check in now.
    pub(crate) fn wake(&mut self, id: &str) {
        self.out.push(ClientMsg::WakeCompanion { id: id.to_owned(), text: String::new() });
        if self.offer_check_in.as_deref() == Some(id) {
            self.offer_check_in = None;
        }
    }

    /// Pause or wake it (shown at once; the engine's list confirms it).
    pub(crate) fn set_awake(&mut self, id: &str, awake: bool) {
        if let Some(v) = self.items.iter_mut().find(|v| v.companion.id == id) {
            v.companion.awake = awake;
        }
        // A Save of the page's form after this doesn't undo it.
        if let Some(d) = self.draft.as_mut().filter(|d| d.saved.id == id) {
            d.saved.awake = awake;
        }
        self.out.push(ClientMsg::SetCompanionAwake { id: id.to_owned(), awake });
    }

    /// Drop an item of its agenda, mark it done or open it again (shown at once; the engine's
    /// list confirms it).
    pub(crate) fn set_agenda(&mut self, id: &str, item: &str, status: byob_protocol::companions::AgendaStatus) {
        if let Some(i) = self.items.iter_mut().find(|v| v.companion.id == id).and_then(|v| v.agenda.iter_mut().find(|i| i.id == item)) {
            i.status = status;
        }
        self.out.push(ClientMsg::SetAgendaItem { companion: id.to_owned(), item: item.to_owned(), status });
    }

    /// Ask before deleting.
    pub(crate) fn ask_delete(&mut self, id: &str) {
        if let Some(v) = self.get(id) {
            self.confirm_delete = Some((id.to_owned(), v.companion.name.clone(), true, false));
        }
    }

    pub(crate) fn ask_delete_room(&mut self, id: &str) {
        if let Some(r) = self.room(id) {
            self.confirm_room_delete = Some((id.to_owned(), r.room.name.clone()));
        }
    }

    /// The delete dialogs, while asked.
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context, t: &crate::theme::Tokens) {
        if let Some((id, name, mut keep, mut forget)) = self.confirm_delete.clone() {
            let body = delete_words(&name, forget);
            let title = format!("Delete this {}?", words::ONE);
            // Nothing of it stays: no work chats to keep.
            let check = (!forget).then_some(("Keep its work chats", &mut keep));
            let also = Some(("Also delete its notes, history and files", &mut forget));
            let confirm = crate::menu::Confirm { title: &title, body: &body, action: "Delete", check, also };
            let choice = confirm.show(ctx, t, egui::Id::unique("companion-delete"));
            match choice {
                crate::menu::Choice::Confirm => {
                    self.confirm_delete = None;
                    self.out.push(ClientMsg::DeleteCompanion { id: id.clone(), keep_chats: keep && !forget, forget });
                    if self.view == View::Companion(id) {
                        self.show_list();
                    }
                }
                crate::menu::Choice::Cancel => self.confirm_delete = None,
                crate::menu::Choice::Waiting => self.confirm_delete = Some((id, name, keep, forget)),
            }
        }
        if let Some((id, name)) = self.confirm_room_delete.clone() {
            let body = format!("{name} and its chat are deleted for good. The {} in it stay. This can't be undone.", words::MANY);
            let title = format!("Delete this {}?", words::ROOM);
            let confirm = crate::menu::Confirm { title: &title, body: &body, action: "Delete", check: None, also: None };
            match confirm.show(ctx, t, egui::Id::unique("room-delete")) {
                crate::menu::Choice::Confirm => {
                    self.confirm_room_delete = None;
                    self.out.push(ClientMsg::DeleteRoom { id: id.clone() });
                    self.show_list();
                }
                crate::menu::Choice::Cancel => self.confirm_room_delete = None,
                crate::menu::Choice::Waiting => {}
            }
        }
    }

    /// What to send the engine.
    pub fn take(&mut self) -> Vec<ClientMsg> {
        std::mem::take(&mut self.out)
    }

    /// Anything waits for you (the nav row's attention dot): a step to allow, or a question.
    pub fn any_waiting(&self, now_ms: i64) -> bool {
        self.items.iter().any(|v| v.state.waiting > 0 || v.state.status == CompanionStatus::Waiting || self.asking(&v.companion.id, now_ms).is_some())
            || !self.waiting.is_empty()
    }

    /// The newest question companion `id` asked you that's still open, if any.
    pub fn asking(&self, id: &str, now_ms: i64) -> Option<ActivityItem> {
        self.questions(id, now_ms).into_iter().next()
    }

    /// The "Waiting for you" inbox: the waiting steps events named, and a row for each
    /// companion whose state counts steps no event here named (an engine started before
    /// this window).
    pub fn inbox(&self) -> Vec<Waiting> {
        let mut rows = self.waiting.clone();
        for v in &self.items {
            let named = self.waiting.iter().filter(|w| w.companion == v.companion.id).count();
            let count = usize::try_from(v.state.waiting).unwrap_or(0);
            if count > named {
                let n = count - named;
                let title = if n == 1 { "A step waits for your answer".to_owned() } else { format!("{n} steps wait for your answer") };
                rows.push(Waiting {
                    companion: v.companion.id.clone(),
                    chat: v.state.chat.clone().or_else(|| v.companion.home.clone()),
                    step: None,
                    title,
                    body: String::new(),
                });
            }
        }
        rows
    }

    /// The sidebar's roster: a question it asked you needs you like a step to allow.
    pub fn roster(&self, now_ms: i64) -> Vec<RosterItem> {
        self.items
            .iter()
            .map(|v| {
                let asks = self.asking(&v.companion.id, now_ms).is_some();
                let mut status = shown_status(v);
                if asks && matches!(status, CompanionStatus::Idle | CompanionStatus::Quiet | CompanionStatus::Other) {
                    status = CompanionStatus::Waiting;
                }
                RosterItem {
                    id: v.companion.id.clone(),
                    name: v.companion.name.clone(),
                    look: v.companion.look.clone(),
                    status,
                    waiting: v.state.waiting > 0 || self.waiting.iter().any(|w| w.companion == v.companion.id) || asks,
                    unseen: self.unseen.contains(&v.companion.id),
                }
            })
            .collect()
    }

    /// The companion whose home chat `chat` is.
    pub fn home_of(&self, chat: &str) -> Option<&CompanionView> {
        self.items.iter().find(|v| v.companion.home.as_deref() == Some(chat))
    }

    /// Chat `chat` was opened: its companion's news counts as seen.
    pub fn seen_chat(&mut self, chat: &str) {
        let ids: Vec<String> = self
            .items
            .iter()
            .filter(|v| v.companion.home.as_deref() == Some(chat) || v.state.chat.as_deref() == Some(chat))
            .map(|v| v.companion.id.clone())
            .collect();
        for id in ids {
            self.unseen.remove(&id);
        }
    }

    /// The toast, while it lasts.
    pub fn live_toast(&mut self) -> Option<Toast> {
        let t = self.toast.as_ref()?;
        let lasts = if t.waiting { TOAST_WAITING_FOR } else { TOAST_FOR };
        if t.at.elapsed() >= lasts {
            self.toast = None;
            return None;
        }
        self.toast.clone()
    }

    /// The toast over the window's bottom right: avatar, what happened, Open and ×. Returns
    /// the chat (or, without one, the companion's page) Open asked for.
    pub fn toast_ui(&mut self, ctx: &egui::Context, t: &crate::theme::Tokens) -> Option<Ask> {
        let toast = self.live_toast()?;
        let lasts = if toast.waiting { TOAST_WAITING_FOR } else { TOAST_FOR };
        ctx.request_repaint_after(lasts.saturating_sub(toast.at.elapsed()));
        let v = self.get(&toast.companion).cloned();
        let mut out = None;
        let mut close = false;
        let screen = ctx.content_rect();
        let w = (screen.width() - 24.0).min(380.0);
        egui::Area::new(egui::Id::unique("companion-toast"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(screen.right() - w - 12.0, screen.bottom() - 132.0))
            .show(ctx, |ui| {
                crate::menu::frame(t).inner_margin(egui::Margin::symmetric(12, 10)).show(ui, |ui| {
                    ui.set_width(w - 24.0);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 10.0;
                        if let Some(v) = &v {
                            let status = toast.waiting.then_some(CompanionStatus::Waiting);
                            avatar::avatar(ui, &v.companion.look, &v.companion.name, 30.0, status);
                        }
                        ui.vertical(|ui| {
                            ui.set_width(w - 24.0 - 40.0 - 10.0);
                            let who = v.as_ref().map_or_else(|| toast.companion.clone(), |v| v.companion.name.clone());
                            let lead = if toast.waiting { format!("{who} is waiting for you") } else { who };
                            ui.label(egui::RichText::new(lead).strong().color(t.text_strong));
                            ui.add(egui::Label::new(egui::RichText::new(&toast.text).color(t.text)).wrap());
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if crate::workspace::dialog_button(ui, t, "Open", true, true, 28.0).clicked() {
                                    out = Some(match &toast.chat {
                                        Some(c) => Ask::Open(c.clone()),
                                        None => Ask::Page(toast.companion.clone()),
                                    });
                                    close = true;
                                }
                                if crate::form::button(ui, t, "Dismiss", true).clicked() {
                                    close = true;
                                }
                            });
                        });
                    });
                });
            });
        if close {
            self.toast = None;
        }
        out
    }
}

/// What deleting companion `name` does, in words (`forget`: nothing of it stays).
fn delete_words(name: &str, forget: bool) -> String {
    if forget {
        format!("{name} stops working for you, and nothing of it stays: its notes, history, files and chats are deleted. This can't be undone.")
    } else {
        format!("{name} stops working for you. Its files stay, and its project becomes an ordinary one. Its home chat stays as an ordinary chat.")
    }
}

/// How it's doing, in a word: the tone of its status line and marks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Working,
    Waiting,
    Resting,
    Paused,
    Quiet,
}

/// What it's doing now, as its page, card and home chat say it: a line ("Working on: Compare
/// shed kits", "Resting until 3:10 PM", "Waiting for you: Run date", "Paused") and what
/// follows ("Then: Site inputs").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Live {
    pub tone: Tone,
    pub line: String,
    pub then: String,
}

/// What a work chat's kind ("Check-in" of "Wren · Check-in · Fri 8:00 AM") means it does.
fn doing_words(kind: &str) -> String {
    match kind {
        "Check-in" => "Checking in".into(),
        "Asked" => "Looking into what you asked".into(),
        "Watch" => "Looking at one of its watches".into(),
        "Hand-off" => "On a task handed to it".into(),
        "Reflection" => "Looking back at your feedback".into(),
        "Work" => "Working on its own".into(),
        "" => words::WORKING.into(),
        other => format!("{}: {other}", words::WORKING),
    }
}

/// What it's doing now (`waiting_on`: the step it waits for you on, if known).
pub fn live(v: &CompanionView, now_ms: i64, chat_title: Option<&str>, waiting_on: Option<&str>) -> Live {
    let next_item = v.agenda.iter().find(|i| i.status == AgendaStatus::Open).map(|i| format!("Then: {}", i.title)).unwrap_or_default();
    let doing = v.work.as_ref().and_then(|w| w.doing.clone());
    match shown_status(v) {
        CompanionStatus::Asleep => Live { tone: Tone::Paused, line: words::PAUSED.into(), then: "Nothing runs on its own until you resume it".into() },
        CompanionStatus::Waiting => Live {
            tone: Tone::Waiting,
            line: match waiting_on.filter(|w| !w.trim().is_empty()) {
                Some(w) => format!("{}: {}", words::WAITING, crate::routines::short(w.trim(), 80)),
                None => words::WAITING.into(),
            },
            then: doing.map(|d| format!("While working on {d}")).unwrap_or_default(),
        },
        CompanionStatus::Working => Live {
            tone: Tone::Working,
            line: match (doing, chat_title) {
                (Some(d), _) => format!("{}: {d}", words::WORKING_ON),
                (None, Some(t)) => doing_words(&work_name(t, &v.companion.name)),
                (None, None) => words::WORKING.into(),
            },
            then: next_item,
        },
        CompanionStatus::Quiet => Live {
            tone: Tone::Quiet,
            line: match v.state.quiet_until {
                Some(at) => format!("{} until {}", words::QUIET, next_words(at, now_ms)),
                None => words::QUIET.into(),
            },
            then: next_item,
        },
        _ => {
            let check_in = v.state.next_wake.map(|at| format!("Next check-in {}", next_words(at, now_ms)));
            let line = match v.work.as_ref() {
                Some(w) => match (w.note.as_str(), w.next.filter(|at| *at > now_ms)) {
                    ("Only check-ins and watches", _) => check_in.clone().unwrap_or_else(|| words::RESTING.into()),
                    ("Out of budget for today", _) => "Done for today: its budget is used up".into(),
                    ("Your turn goes first", _) => "Letting your chats go first".into(),
                    ("Waiting for a free slot", _) => "Waiting for another companion to finish".replace("companion", words::ONE),
                    (_, Some(at)) => format!("{} until {}", words::RESTING, next_words(at, now_ms)),
                    ("Starting" | "Busy", _) => "About to start on something".into(),
                    // No work of its own here (this byob doesn't run it): its check-ins.
                    ("", None) => check_in.clone().unwrap_or_else(|| words::RESTING.into()),
                    (note, None) => note.to_owned(),
                },
                None => check_in.clone().unwrap_or_else(|| words::RESTING.into()),
            };
            let then = if next_item.is_empty() || line.starts_with("Next check-in") { check_in.filter(|c| *c != line).unwrap_or_default() } else { next_item };
            Live { tone: Tone::Resting, line, then }
        }
    }
}

/// What it's doing now, when it asked you something still open (`asking`): between runs it
/// needs you ("Asks you: Which spot for the shed?"), and what it does follows. While it
/// works, waits on a step or is paused, that comes first.
pub fn with_question(l: Live, asking: Option<&ActivityItem>) -> Live {
    match (l.tone, asking) {
        (Tone::Resting | Tone::Quiet, Some(q)) => {
            let title = q.title.trim();
            let line = if title.is_empty() { words::ASKS.to_owned() } else { format!("{}: {}", words::ASKS, crate::routines::short(title, 80)) };
            Live { tone: Tone::Waiting, line, then: l.line }
        }
        _ => l,
    }
}

/// Its status as shown: asleep while paused, else what the engine says.
pub fn shown_status(v: &CompanionView) -> CompanionStatus {
    if !v.companion.awake {
        return CompanionStatus::Asleep;
    }
    if v.state.waiting > 0 {
        return CompanionStatus::Waiting;
    }
    v.state.status
}

/// Its status line: "Working on: Compare shed kits", "Checking in", "Waiting for you",
/// "Resting until 3:10 PM", "Next check-in 8:00 AM", "Paused".
pub fn status_line(v: &CompanionView, now_ms: i64, chat_title: Option<&str>) -> String {
    live(v, now_ms, chat_title, None).line
}

/// A work chat's title without the companion's name: "Wren · Check-in · Fri 8:00 AM" is
/// "Check-in".
pub(crate) fn work_name(title: &str, name: &str) -> String {
    let parts: Vec<&str> = title.split(" · ").collect();
    match parts.as_slice() {
        [who, what, ..] if who.eq_ignore_ascii_case(name) => (*what).to_owned(),
        _ => title.to_owned(),
    }
}

/// "8:00 AM" today, "tomorrow at 8:00 AM", "on Friday at 8:00 AM".
fn next_words(at: i64, now: i64) -> String {
    let w = crate::routines::when_ms(at, now);
    match w.split_once(", ") {
        Some(("Today", time)) => time.to_owned(),
        _ => crate::routines::when_in_sentence(at, now),
    }
}

/// What replies need about companions, kept in the context each frame: who each is (for an
/// entry's avatar and name), the chat's companion, the room's members, and whether feedback
/// can be sent.
#[derive(Clone, Default)]
pub struct Known {
    pub people: std::sync::Arc<Vec<(String, String, Look)>>,
    /// The chat in view: its id, and its companion if it is one of theirs.
    pub chat: Option<String>,
    pub companion: Option<String>,
    /// The chat in view is a room's.
    pub room: bool,
    /// The engine takes `Feedback`.
    pub feedback: bool,
}

fn known_id() -> egui::Id {
    egui::Id::unique("companions-known")
}

fn ask_id() -> egui::Id {
    egui::Id::unique("companions-ask")
}

/// Something a click in the transcript asked.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    /// Open a chat (a digest's work chat).
    Open(String),
    /// Open companion `id`'s page.
    Page(String),
    /// Send this.
    Send(Box<ClientMsg>),
}

impl Companions {
    /// Put this frame's companions where the transcript finds them.
    pub fn share(&self, ctx: &egui::Context, chat: Option<(&str, Option<&str>)>, feedback: bool) {
        let people = self.items.iter().map(|v| (v.companion.id.clone(), v.companion.name.clone(), v.companion.look.clone())).collect();
        let (chat_id, origin) = chat.map_or((None, None), |(c, o)| (Some(c.to_owned()), o));
        let parsed = origin.map(Origin::parse);
        let known = Known {
            people: std::sync::Arc::new(people),
            chat: chat_id,
            companion: parsed.as_ref().and_then(|o| o.companion().map(str::to_owned)),
            room: parsed.as_ref().is_some_and(|o| o.room().is_some()),
            feedback,
        };
        ctx.data_mut(|d| d.insert_temp(known_id(), known));
    }
}

/// What [`Companions::share`] put there this frame.
pub fn known(ctx: &egui::Context) -> Known {
    ctx.data(|d| d.get_temp::<Known>(known_id())).unwrap_or_default()
}

/// Ask the app something from the transcript.
pub fn ask(ctx: &egui::Context, a: Ask) {
    ctx.data_mut(|d| {
        let mut list: Vec<Ask> = d.get_temp(ask_id()).unwrap_or_default();
        list.push(a);
        d.insert_temp(ask_id(), list);
    });
}

/// What the transcript asked this frame.
pub fn take_asks(ctx: &egui::Context) -> Vec<Ask> {
    ctx.data_mut(|d| d.remove_temp::<Vec<Ask>>(ask_id())).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_protocol::companions::{Companion, CompanionState};

    fn view(id: &str, state: CompanionState) -> CompanionView {
        CompanionView {
            companion: Companion { id: id.into(), name: id.to_uppercase(), ..Companion::default() },
            state,
            routines: vec![],
            agenda: vec![],
            work: None,
        }
    }

    #[test]
    fn work_chat_titles_lose_the_name() {
        assert_eq!(work_name("Wren · Check-in · Fri 8:00 AM", "Wren"), "Check-in");
        assert_eq!(work_name("Garden club", "Wren"), "Garden club");
    }

    #[test]
    fn status_lines_say_what_it_does() {
        let now = 1_700_000_000_000;
        let mut v = view("wren", CompanionState { status: CompanionStatus::Working, ..CompanionState::default() });
        assert_eq!(status_line(&v, now, Some("Wren · Check-in · Fri 8:00 AM")), "Checking in");
        v.work = Some(byob_protocol::companions::WorkState {
            pace: byob_protocol::companions::Pace::Always,
            free: true,
            doing: Some("Compare shed kits".into()),
            next: None,
            runs_today: 1,
            tokens_today: 0,
            run_budget: None,
            token_budget: None,
            held_today: 0,
            note: String::new(),
        });
        assert_eq!(status_line(&v, now, Some("Wren · Work · Fri 8:00 AM")), "Working on: Compare shed kits", "its own work says what it works on");
        v.work = None;
        v.state = CompanionState { waiting: 1, ..CompanionState::default() };
        assert_eq!(status_line(&v, now, None), "Waiting for you");
        assert_eq!(live(&v, now, None, Some("Run date")).line, "Waiting for you: Run date", "what it waits on, when known");
        v.state = CompanionState::default();
        v.companion.awake = false;
        assert_eq!(status_line(&v, now, None), "Paused");
        v.companion.awake = true;
        v.state.next_wake = Some(now + 60_000);
        assert!(status_line(&v, now, None).starts_with("Next check-in "));
    }

    /// Between runs of its own work it rests until a time, and says what's next; a reason
    /// it can't work reads as words, not the engine's note.
    #[test]
    fn resting_says_until_when_and_what_next() {
        let now = 1_700_000_000_000;
        let mut v = view("wren", CompanionState::default());
        let work = |note: &str, next: Option<i64>| byob_protocol::companions::WorkState {
            pace: byob_protocol::companions::Pace::Always,
            free: true,
            doing: None,
            next,
            runs_today: 0,
            tokens_today: 0,
            run_budget: None,
            token_budget: None,
            held_today: 0,
            note: note.into(),
        };
        v.work = Some(work("Resting", Some(now + 10 * 60_000)));
        v.agenda = vec![byob_protocol::companions::AgendaItem { id: "a1".into(), title: "Site inputs".into(), ..Default::default() }];
        let l = live(&v, now, None, None);
        assert_eq!(l.tone, Tone::Resting);
        assert!(l.line.starts_with("Resting until "), "{l:?}");
        assert_eq!(l.then, "Then: Site inputs");
        v.work = Some(work("Out of budget for today", None));
        assert_eq!(live(&v, now, None, None).line, "Done for today: its budget is used up");
        v.work = Some(work("Your turn goes first", None));
        assert_eq!(live(&v, now, None, None).line, "Letting your chats go first");
        // Regression: with no work of its own running in this byob (no note, no next), it
        // said "About to start on something" forever; and "Busy" showed as the engine's word.
        v.state.next_wake = Some(now + 60_000);
        v.work = Some(work("", None));
        assert!(live(&v, now, None, None).line.starts_with("Next check-in "), "{:?}", live(&v, now, None, None));
        v.work = Some(work("Busy", None));
        assert_eq!(live(&v, now, None, None).line, "About to start on something");
    }

    #[test]
    fn waiting_comes_from_events_and_state() {
        let mut c = Companions::default();
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState { waiting: 2, ..CompanionState::default() })], rooms: vec![] }, false);
        assert_eq!(c.inbox().len(), 1, "a row for steps no event named");
        let ev = ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "Wren".into(),
            chat: Some("c2".into()),
            kind: CompanionEventKind::Waiting,
            title: "Send an email to the club".into(),
            body: String::new(),
            step: Some(7),
        };
        c.apply(&ev, false);
        c.apply(&ev, false);
        let rows = c.inbox();
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].step, Some(7));
        assert!(c.toast.as_ref().is_some_and(|t| t.waiting), "a waiting step toasts even on the desktop");
        assert!(c.any_waiting(0));
        // Answered: the engine's state no longer counts it.
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        assert!(c.inbox().is_empty() && !c.any_waiting(0));
    }

    #[test]
    fn reports_are_unseen_until_looked_at() {
        let mut c = Companions::default();
        let mut v = view("wren", CompanionState::default());
        v.companion.home = Some("home".into());
        c.apply(&ServerMsg::Companions { items: vec![v], rooms: vec![] }, false);
        let ev = |kind| ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: String::new(),
            chat: None,
            kind,
            title: "Club work day".into(),
            body: String::new(),
            step: None,
        };
        c.apply(&ev(CompanionEventKind::Reported), false);
        assert!(c.toast.is_none(), "the desktop notifies about reports itself");
        assert!(c.roster(0)[0].unseen);
        c.seen_chat("home");
        assert!(!c.roster(0)[0].unseen);
        c.apply(&ev(CompanionEventKind::Reported), true);
        assert_eq!(c.toast.as_ref().map(|t| t.text.as_str()), Some("Club work day"));
    }

    /// The New flow's check-in time goes with the companion (the engine moves its Check-in
    /// watch); nothing waits for the watch to turn up and moves it afterwards.
    #[test]
    fn a_new_companion_opens_with_its_check_in_time() {
        let mut c = Companions::default();
        c.save(Companion { name: "Wren".into(), ..Companion::default() }, Some((7, 30)));
        let sent = c.take();
        let [ClientMsg::SaveCompanion { companion }] = sent.as_slice() else { panic!("{sent:?}") };
        assert_eq!(companion.extra.get(byob_protocol::companions::CHECK_IN_FIELD).and_then(|v| v.as_str()), Some("07:30"));
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        assert_eq!(c.view, View::Companion("wren".into()));
        assert_eq!(c.offer_check_in.as_deref(), Some("wren"));
        assert!(c.take().iter().all(|m| !matches!(m, ClientMsg::SaveRoutine { .. })));
        // Settings saves leave it alone.
        c.save(Companion { id: "wren".into(), name: "Wren".into(), ..Companion::default() }, None);
        assert!(matches!(c.take().as_slice(), [ClientMsg::SaveCompanion { companion }] if companion.extra.is_empty()));
    }

    fn waiting_event(step: u64, what: &str) -> ServerMsg {
        // As the engine sends it: who waits in the title, the step in the body.
        ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "WREN".into(),
            chat: Some("c2".into()),
            kind: CompanionEventKind::Waiting,
            title: "WREN is waiting for you".into(),
            body: what.into(),
            step: Some(step),
        }
    }

    #[test]
    fn the_inbox_and_toast_name_the_step_not_who_waits() {
        let mut c = Companions::default();
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState { waiting: 1, ..CompanionState::default() })], rooms: vec![] }, false);
        c.apply(&waiting_event(7, "Send an email to the club"), false);
        assert_eq!(c.inbox().first().map(|w| w.title.as_str()), Some("Send an email to the club"));
        assert_eq!(c.toast.as_ref().map(|t| t.text.as_str()), Some("Send an email to the club"), "the toast's lead already says who waits");
    }

    #[test]
    fn an_answered_step_leaves_the_inbox_while_another_waits() {
        let mut c = Companions::default();
        let listed = |n| ServerMsg::Companions { items: vec![view("wren", CompanionState { waiting: n, ..CompanionState::default() })], rooms: vec![] };
        c.apply(&listed(1), false);
        c.apply(&waiting_event(7, "Send an email"), false);
        c.apply(&listed(2), false);
        c.apply(&waiting_event(8, "Run a command"), false);
        assert_eq!(c.inbox().len(), 2);
        // One of them was answered: the engine counts one.
        c.apply(&listed(1), false);
        let rows = c.inbox();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].step, Some(8));
    }

    #[test]
    fn news_while_paged_back_starts_the_activity_from_the_newest() {
        let item = |at: i64| ActivityItem { at, kind: "woke".into(), ..ActivityItem::default() };
        let mut c = Companions::default();
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        c.open("wren");
        c.apply(&ServerMsg::CompanionActivity { companion: "wren".into(), items: vec![item(30), item(20)] }, false);
        c.ask_activity("wren", Some(20));
        c.apply(&ServerMsg::CompanionActivity { companion: "wren".into(), items: vec![item(10)] }, false);
        assert_eq!(c.activity("wren").len(), 3);
        // It reported: the tab asks again from the newest, and that answer replaces the list.
        c.apply(&waiting_event(9, "Send"), false);
        assert!(c.take().iter().any(|m| matches!(m, ClientMsg::ListCompanionActivity { before: None, .. })));
        c.apply(&ServerMsg::CompanionActivity { companion: "wren".into(), items: vec![item(40), item(30), item(20)] }, false);
        assert_eq!(c.activity("wren").iter().map(|i| i.at).collect::<Vec<_>>(), [40, 30, 20]);
    }

    #[test]
    fn only_the_companion_you_made_opens() {
        let mut c = Companions::default();
        c.apply(&ServerMsg::Companions { items: vec![], rooms: vec![] }, false);
        c.save(Companion { name: "Finch".into(), ..Companion::default() }, None);
        // A chat made another one meanwhile.
        c.apply(&ServerMsg::Companions { items: vec![view("robin", CompanionState::default())], rooms: vec![] }, false);
        assert_eq!(c.view, View::List);
        c.apply(
            &ServerMsg::Companions { items: vec![view("robin", CompanionState::default()), view("finch", CompanionState::default())], rooms: vec![] },
            false,
        );
        assert_eq!(c.view, View::Companion("finch".into()));
    }

    #[test]
    fn saving_the_form_keeps_what_changed_meanwhile() {
        use byob_types::config::Approvals;
        let mut wren = view("wren", CompanionState::default());
        wren.companion.goals = vec![byob_protocol::companions::Goal { id: "g1".into(), text: "Club mail".into(), ..Default::default() }];
        let mut c = Companions::default();
        c.apply(&ServerMsg::Companions { items: vec![wren.clone()], rooms: vec![] }, false);
        c.open("wren");
        if let Some(d) = &mut c.draft {
            d.about = "Short and friendly.".into();
        }
        // You pause it; it gets an "Always" grant and writes its progress.
        c.set_awake("wren", false);
        let mut later = wren.clone();
        later.companion.awake = false;
        later.companion.grants = vec!["web_fetch".into()];
        later.companion.goals[0].progress = "Read 3 threads".into();
        c.apply(&ServerMsg::Companions { items: vec![later], rooms: vec![] }, false);
        let saved = c.draft.as_ref().map(settings::Draft::companion).unwrap().unwrap();
        assert!(!saved.awake, "Save doesn't wake it again");
        assert_eq!(saved.grants, ["web_fetch"]);
        assert_eq!(saved.goals[0].progress, "Read 3 threads");
        assert_eq!(saved.about, "Short and friendly.", "your change stays");
        assert_eq!(saved.unattended, Approvals::ReadOnly);
    }
}
