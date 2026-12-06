//! Companions: named helpers that keep working toward goals you give them while byob runs
//! (see `byob_types::companion`). The engine keeps them (cap `companions`); this keeps what it
//! last said, what waits for you, which reports you haven't seen, and the Companions page's
//! state: the list ("Waiting for you", a card each, rooms), a companion's page (Activity,
//! Goals, Watches, What it has learned, Settings), the New flow and the room form.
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

use byob_protocol::companions::{ActivityItem, CompanionEventKind, CompanionStatus, CompanionView, Look, RoomView, words};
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
    #[default]
    Activity,
    Goals,
    Watches,
    Learned,
    Settings,
}

impl Tab {
    pub const ALL: [(Tab, &'static str); 5] =
        [(Tab::Activity, "Activity"), (Tab::Goals, "Goals"), (Tab::Watches, "Watches"), (Tab::Learned, "What it has learned"), (Tab::Settings, "Settings")];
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

/// How long after a new companion is listed its Check-in watch may still turn up to take the
/// New flow's time. Later, a watch it owns is one you added: its time is yours.
const CHECK_IN_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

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
    /// A new companion was saved: the ids before, its name, and the check-in time asked for.
    creating: Option<(BTreeSet<String>, String, Option<(u32, u32)>)>,
    /// A new companion's check-in time to set once its Check-in watch is listed (the engine
    /// lists that with the companion; after [`CHECK_IN_WAIT`] a watch of its is yours).
    pending_check_in: Option<(String, (u32, u32), web_time::Instant)>,
    /// Just made: its page offers Check in now.
    pub offer_check_in: Option<String>,
    /// Delete asked about: id, name, keep its chats.
    confirm_delete: Option<(String, String, bool)>,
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
                self.items.clone_from(items);
                self.rooms.clone_from(rooms);
                self.listed = true;
                self.on_list();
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
                if self.view == View::Companion(companion.clone()) && self.tab == Tab::Activity {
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
        if let Some((before, name, at)) = &self.creating
            && let Some(new) = self.items.iter().find(|v| !before.contains(&v.companion.id) && v.companion.name.eq_ignore_ascii_case(name))
        {
            let id = new.companion.id.clone();
            if let Some(at) = *at {
                self.pending_check_in = Some((id.clone(), at, web_time::Instant::now()));
            }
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

    /// Open companion `id`'s page (at Activity).
    pub fn open(&mut self, id: &str) {
        self.view = View::Companion(id.to_owned());
        self.tab = Tab::Activity;
        self.draft = self.get(id).map(|v| settings::Draft::of(&v.companion));
        self.unseen.remove(id);
        self.ask_activity(id, None);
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

    /// Save a companion: an empty id makes a new one (opened once listed, its check-in at
    /// `check_in` when given).
    pub(crate) fn save(&mut self, companion: byob_protocol::companions::Companion, check_in: Option<(u32, u32)>) {
        if companion.id.is_empty() {
            let name = companion.name.split_whitespace().collect::<Vec<_>>().join(" ");
            self.creating = Some((self.items.iter().map(|v| v.companion.id.clone()).collect(), name, check_in));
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

    /// Ask before deleting.
    pub(crate) fn ask_delete(&mut self, id: &str) {
        if let Some(v) = self.get(id) {
            self.confirm_delete = Some((id.to_owned(), v.companion.name.clone(), true));
        }
    }

    pub(crate) fn ask_delete_room(&mut self, id: &str) {
        if let Some(r) = self.room(id) {
            self.confirm_room_delete = Some((id.to_owned(), r.room.name.clone()));
        }
    }

    /// The delete dialogs, while asked.
    pub(crate) fn dialogs(&mut self, ctx: &egui::Context, t: &crate::theme::Tokens) {
        if let Some((id, name, mut keep)) = self.confirm_delete.clone() {
            let body =
                format!("{name} stops working for you. Its files stay, and its project becomes an ordinary one. Its home chat stays as an ordinary chat.");
            let title = format!("Delete this {}?", words::ONE);
            let confirm = crate::menu::Confirm { title: &title, body: &body, action: "Delete", check: Some(("Keep its work chats", &mut keep)) };
            let choice = confirm.show(ctx, t, egui::Id::unique("companion-delete"));
            match choice {
                crate::menu::Choice::Confirm => {
                    self.confirm_delete = None;
                    self.out.push(ClientMsg::DeleteCompanion { id: id.clone(), keep_chats: keep });
                    if self.view == View::Companion(id) {
                        self.show_list();
                    }
                }
                crate::menu::Choice::Cancel => self.confirm_delete = None,
                crate::menu::Choice::Waiting => self.confirm_delete = Some((id, name, keep)),
            }
        }
        if let Some((id, name)) = self.confirm_room_delete.clone() {
            let body = format!("{name} goes; its chat stays, as an ordinary chat.");
            let title = format!("Delete this {}?", words::ROOM);
            let confirm = crate::menu::Confirm { title: &title, body: &body, action: "Delete", check: None };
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

    /// What to send the engine. `routines` (the engine's list): a new companion's Check-in
    /// watch, once listed, moves to the time the New flow asked for.
    pub fn take(&mut self, routines: &[byob_protocol::routines::RoutineView]) -> Vec<ClientMsg> {
        if self.pending_check_in.as_ref().is_some_and(|(_, _, since)| since.elapsed() >= CHECK_IN_WAIT) {
            self.pending_check_in = None;
        }
        if let Some((id, (h, m), _)) = self.pending_check_in.clone()
            && let Some(v) = routines.iter().find(|v| {
                v.routine.companion.as_deref() == Some(id.as_str())
                    && v.routine.when.iter().any(|t| matches!(t, byob_protocol::routines::Trigger::Schedule { .. }))
            })
        {
            self.pending_check_in = None;
            let mut r = v.routine.clone();
            let at = format!("{h:02}:{m:02}");
            let mut changed = false;
            if let Some(byob_protocol::routines::Trigger::Schedule { at: a, .. }) =
                r.when.iter_mut().find(|t| matches!(t, byob_protocol::routines::Trigger::Schedule { .. }))
                && *a != at
            {
                *a = at;
                changed = true;
            }
            if changed {
                self.out.push(ClientMsg::SaveRoutine { routine: r });
            }
        }
        std::mem::take(&mut self.out)
    }

    /// Anything waits for you (the nav row's attention dot).
    pub fn any_waiting(&self) -> bool {
        self.items.iter().any(|v| v.state.waiting > 0 || v.state.status == CompanionStatus::Waiting) || !self.waiting.is_empty()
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

    /// The sidebar's roster.
    pub fn roster(&self) -> Vec<RosterItem> {
        self.items
            .iter()
            .map(|v| RosterItem {
                id: v.companion.id.clone(),
                name: v.companion.name.clone(),
                look: v.companion.look.clone(),
                status: shown_status(v),
                waiting: v.state.waiting > 0 || self.waiting.iter().any(|w| w.companion == v.companion.id),
                unseen: self.unseen.contains(&v.companion.id),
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

/// Its status line: "Working: Check-in", "Waiting for you", "Next check-in 8:00 AM", "Asleep".
pub fn status_line(v: &CompanionView, now_ms: i64, chat_title: Option<&str>) -> String {
    match shown_status(v) {
        CompanionStatus::Asleep => "Asleep".to_owned(),
        CompanionStatus::Waiting => "Waiting for you".to_owned(),
        CompanionStatus::Working => match chat_title {
            Some(t) => format!("Working: {}", work_name(t, &v.companion.name)),
            None => "Working".to_owned(),
        },
        CompanionStatus::Quiet => match v.state.next_wake {
            Some(at) => format!("Quiet hours; next check-in {}", next_words(at, now_ms)),
            None => "Quiet hours".to_owned(),
        },
        _ => match v.state.next_wake {
            Some(at) => format!("Next check-in {}", next_words(at, now_ms)),
            None => "Idle".to_owned(),
        },
    }
}

/// A work chat's title without the companion's name: "Wren · Check-in · Fri 8:00 AM" is
/// "Check-in".
fn work_name(title: &str, name: &str) -> String {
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
        CompanionView { companion: Companion { id: id.into(), name: id.to_uppercase(), ..Companion::default() }, state, routines: vec![] }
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
        assert_eq!(status_line(&v, now, Some("Wren · Check-in · Fri 8:00 AM")), "Working: Check-in");
        v.state = CompanionState { waiting: 1, ..CompanionState::default() };
        assert_eq!(status_line(&v, now, None), "Waiting for you");
        v.state = CompanionState::default();
        v.companion.awake = false;
        assert_eq!(status_line(&v, now, None), "Asleep");
        v.companion.awake = true;
        v.state.next_wake = Some(now + 60_000);
        assert!(status_line(&v, now, None).starts_with("Next check-in "));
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
        assert!(c.any_waiting());
        // Answered: the engine's state no longer counts it.
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        assert!(c.inbox().is_empty() && !c.any_waiting());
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
        assert!(c.roster()[0].unseen);
        c.seen_chat("home");
        assert!(!c.roster()[0].unseen);
        c.apply(&ev(CompanionEventKind::Reported), true);
        assert_eq!(c.toast.as_ref().map(|t| t.text.as_str()), Some("Club work day"));
    }

    #[test]
    fn a_new_companion_opens_and_its_check_in_moves() {
        use byob_protocol::routines::{Routine, RoutineView, Trigger};
        let mut c = Companions::default();
        c.save(Companion { name: "Wren".into(), ..Companion::default() }, Some((7, 30)));
        assert!(matches!(c.take(&[]).as_slice(), [ClientMsg::SaveCompanion { .. }]));
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        assert_eq!(c.view, View::Companion("wren".into()));
        assert_eq!(c.offer_check_in.as_deref(), Some("wren"));
        let check_in = RoutineView {
            routine: Routine {
                id: "wren-check-in".into(),
                name: "Check-in".into(),
                companion: Some("wren".into()),
                when: vec![Trigger::Schedule { rule: "FREQ=DAILY".into(), at: "08:00".into(), zone: None, start: None }],
                ..Routine::default()
            },
            ..RoutineView::default()
        };
        let sent = c.take(&[check_in]);
        let saved = sent.iter().find_map(|m| match m {
            ClientMsg::SaveRoutine { routine } => Some(routine.clone()),
            _ => None,
        });
        assert!(matches!(saved.and_then(|r| r.when.first().cloned()), Some(Trigger::Schedule { at, .. }) if at == "07:30"));
        assert!(c.take(&[]).is_empty(), "once");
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
        assert!(c.take(&[]).iter().any(|m| matches!(m, ClientMsg::ListCompanionActivity { before: None, .. })));
        c.apply(&ServerMsg::CompanionActivity { companion: "wren".into(), items: vec![item(40), item(30), item(20)] }, false);
        assert_eq!(c.activity("wren").iter().map(|i| i.at).collect::<Vec<_>>(), [40, 30, 20]);
    }

    #[test]
    fn a_watch_added_later_keeps_its_own_time() {
        use byob_protocol::routines::{Routine, RoutineView, Trigger};
        let mut c = Companions::default();
        c.save(Companion { name: "Wren".into(), ..Companion::default() }, Some((8, 0)));
        c.apply(&ServerMsg::Companions { items: vec![view("wren", CompanionState::default())], rooms: vec![] }, false);
        // No check-in routine came with it (the engine wakes it itself).
        assert!(c.take(&[]).iter().all(|m| !matches!(m, ClientMsg::SaveRoutine { .. })));
        if let Some(p) = &mut c.pending_check_in {
            p.2 = web_time::Instant::now().checked_sub(CHECK_IN_WAIT + std::time::Duration::from_secs(1)).unwrap();
        }
        // Later you add a watch at 17:00: it stays at 17:00.
        let watch = RoutineView {
            routine: Routine {
                id: "wren-tests".into(),
                name: "Overnight tests".into(),
                companion: Some("wren".into()),
                when: vec![Trigger::Schedule { rule: "FREQ=DAILY".into(), at: "17:00".into(), zone: None, start: None }],
                ..Routine::default()
            },
            ..RoutineView::default()
        };
        assert!(c.take(&[watch]).iter().all(|m| !matches!(m, ClientMsg::SaveRoutine { .. })), "your watch's time isn't moved");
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
