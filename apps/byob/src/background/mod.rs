//! Running in the background: closing the window can hide it instead of quitting (the
//! engine, the browser server and routines go on), a tray icon brings it back, one byob per
//! data folder, notifications, and starting at login.
//!
//! Everything that happens outside the window (the tray, the instance listener, notification
//! clicks) arrives as an [`Event`] on the [`Bus`], which wakes the window so `App::logic` (run
//! even while the window is hidden) handles it on the main thread.
//!
//! Where a window can't be hidden (Wayland: winit can't unmap one), it is closed instead and
//! byob waits without one ([`Background::wait_to_reopen`]); showing it opens a new window.
//!
//! Companions reach you here too: their events ([`ServerMsg::CompanionEvent`]) are
//! notifications (an approval with Allow and Deny where the desktop has buttons), held during
//! a companion's quiet hours and shown as one summary when they end; the tray lists them
//! (Talk, Check in now, Pause or Wake) and what waits for you; `byob --check-in NAME` asks
//! the running byob to wake one.

pub mod autostart;
pub mod instance;
pub mod notify;
#[cfg(all(unix, not(target_os = "macos")))]
mod pixels;
pub mod tray;
#[cfg(all(unix, not(target_os = "macos")))]
mod xembed;

use std::collections::BTreeMap;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};

use byob_protocol::companions::{CompanionEventKind, CompanionStatus, CompanionView};
use byob_protocol::routines::{RoutineView, RunStatus};
use byob_protocol::{ClientMsg, Connection, RoutineEventKind, ServerMsg};
use byob_store::KeepRunning;
use byob_ui_egui::ByobApp;
use chrono::{DateTime, Utc};

/// Something for the window to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// Show the window and bring it to the front (the tray, a second launch).
    Show,
    /// Quit for real (the tray's Quit byob).
    Quit,
    /// Pause or resume routines (the tray).
    TogglePause,
    /// Run a routine now, by id (the tray's Run ▸, `byob --run-routine`).
    Run(String),
    /// Have a companion check in now, by id (the tray, `byob --check-in`).
    CheckIn(String),
    /// Open a companion's home chat, by id (the tray's Talk).
    Talk(String),
    /// Pause or wake a companion, by id (the tray).
    ToggleAwake(String),
    /// Open the first chat that waits for you (the tray's "N waiting for you").
    OpenWaiting,
    /// A minute went by (while notes are held for quiet hours).
    Tick,
    /// A notification was clicked: its action id (`""`: none), or one of its buttons'.
    Clicked(String),
    /// Whether a tray host shows our icon (it can come and go).
    TrayHost(bool),
    /// The engine has something for the background's own connection.
    Engine,
}

/// Where [`Event`]s go; cheap to clone, usable from any thread.
#[derive(Clone)]
pub struct Bus {
    tx: Sender<Event>,
    /// The window to wake (none between windows).
    ctx: Arc<Mutex<Option<egui::Context>>>,
    /// The routines (id, name), for `run <name>` from another launch.
    routines: Arc<Mutex<Vec<(String, String)>>>,
    /// The companions (id, name), for `wake <name>` from another launch.
    companions: Arc<Mutex<Vec<(String, String)>>>,
}

impl Bus {
    pub fn new() -> (Self, Receiver<Event>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { tx, ctx: Arc::default(), routines: Arc::default(), companions: Arc::default() }, rx)
    }

    /// The companion `name` (or id) stands for, ignoring case.
    pub fn find_companion(&self, name: &str) -> Option<String> {
        let name = name.trim();
        let list = self.companions.lock().unwrap_or_else(PoisonError::into_inner);
        list.iter().find(|(id, n)| id == name || n.to_lowercase() == name.to_lowercase()).map(|(id, _)| id.clone())
    }

    fn set_companions(&self, items: &[CompanionView]) {
        *self.companions.lock().unwrap_or_else(PoisonError::into_inner) = items.iter().map(|v| (v.companion.id.clone(), v.companion.name.clone())).collect();
    }

    /// Wake this window for every event from now on (events before it wait for its first frame).
    pub fn attach(&self, ctx: &egui::Context) {
        *self.ctx.lock().unwrap_or_else(PoisonError::into_inner) = Some(ctx.clone());
        ctx.request_repaint();
    }

    /// The window is gone.
    fn detach(&self) {
        *self.ctx.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// What wakes the background when the engine sends its connection something.
    pub fn engine_waker(&self) -> byob_agent::Waker {
        let bus = self.clone();
        Arc::new(move || bus.send(Event::Engine))
    }

    /// The routine `name` (or id) stands for, ignoring case.
    pub fn find_routine(&self, name: &str) -> Option<String> {
        let name = name.trim();
        let list = self.routines.lock().unwrap_or_else(PoisonError::into_inner);
        list.iter().find(|(id, n)| id == name || n.eq_ignore_ascii_case(name)).map(|(id, _)| id.clone())
    }

    fn set_routines(&self, items: &[RoutineView]) {
        *self.routines.lock().unwrap_or_else(PoisonError::into_inner) = items.iter().map(|v| (v.routine.id.clone(), v.routine.name.clone())).collect();
    }

    pub fn send(&self, event: Event) {
        let _ = self.tx.send(event);
        if let Some(ctx) = &*self.ctx.lock().unwrap_or_else(PoisonError::into_inner) {
            ctx.request_repaint();
        }
    }
}

/// Whether any routine is on and scheduled (the engine's state, as the window has it).
fn routines_on(ui: &ByobApp) -> bool {
    ui.routines_active()
}

/// A routine event as a notification: its title and body. A report is "<routine>: <what it
/// found>"; waiting and failing say so plainly (the engine's titles do), with a short body.
pub fn note_for(kind: RoutineEventKind, name: &str, title: &str, body: &str) -> (String, String) {
    let short = |s: &str, max: usize| {
        let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.chars().count() <= max { line } else { format!("{}…", line.chars().take(max.saturating_sub(1)).collect::<String>()) }
    };
    match kind {
        RoutineEventKind::Waiting if title.is_empty() => (format!("{name} is waiting for you"), short(body, 200)),
        RoutineEventKind::Waiting | RoutineEventKind::Failed => (short(title, 120), short(body, 200)),
        // A report's body is Markdown; a notification shows text as is.
        _ if title.starts_with(name) => (short(title, 120), short(&byob_ui_egui::markdown::plain_text(body), 300)),
        _ => (short(&format!("{name}: {title}"), 120), short(&byob_ui_egui::markdown::plain_text(body), 300)),
    }
}

/// A line cut to `max` characters, its whitespace as single spaces.
fn short(s: &str, max: usize) -> String {
    let line = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() <= max { line } else { format!("{}…", line.chars().take(max.saturating_sub(1)).collect::<String>()) }
}

/// A companion's event as a notification, or `None` for one that isn't news on the desktop
/// (a hand-off, a note it learned). Waiting: "Wren is waiting for you", the step, Allow and
/// Deny (`step`); a digest or message: "Wren: <title>" and its words; a failure as it is.
/// A click opens the chat it's about.
pub fn companion_note(kind: CompanionEventKind, name: &str, title: &str, body: &str, chat: Option<&str>, step: Option<u64>) -> Option<notify::Note> {
    let (title, body, buttons) = match kind {
        CompanionEventKind::Waiting => {
            let title = if title.is_empty() { format!("{name} is waiting for you") } else { short(title, 120) };
            let buttons = step
                .map(|s| vec![(notify::approve_action(s, true), "Allow".to_owned()), (notify::approve_action(s, false), "Deny".to_owned())])
                .unwrap_or_default();
            (title, short(body, 200), buttons)
        }
        CompanionEventKind::Reported | CompanionEventKind::Message => {
            let title = if title.starts_with(name) { short(title, 120) } else { short(&format!("{name}: {title}"), 120) };
            (title, short(&byob_ui_egui::markdown::plain_text(body), 300), Vec::new())
        }
        CompanionEventKind::Failed => (short(title, 120), short(body, 200), Vec::new()),
        _ => return None,
    };
    Some(notify::Note { title, body, action: chat.map(str::to_owned), buttons })
}

/// Whether it's companion `v`'s quiet hours at `now`, as the engine said (until when).
pub fn quiet_now(v: &CompanionView, now: DateTime<Utc>) -> bool {
    v.state.quiet_until.is_some_and(|until| now.timestamp_millis() < until)
}

/// Shows notifications (the desktop's; tests record them).
pub trait Notify {
    fn notify(&mut self, title: &str, body: &str, action: Option<&str>);

    /// A notification with buttons (where the desktop has them).
    fn notify_note(&mut self, note: notify::Note) {
        self.notify(&note.title, &note.body, note.action.as_deref());
    }
}

impl Notify for notify::Notifier {
    fn notify(&mut self, title: &str, body: &str, action: Option<&str>) {
        notify::Notifier::notify(self, title, body, action);
    }

    fn notify_note(&mut self, note: notify::Note) {
        notify::Notifier::notify_note(self, note);
    }
}

/// The background's own engine connection: routine events become notifications and the
/// tray's menu follows the routines, whether or not a window is open.
#[derive(Default)]
struct EngineLink {
    conn: Option<Box<dyn Connection>>,
    routines: Vec<RoutineView>,
    /// The engine's Pause routines.
    paused: bool,
    companions: Vec<CompanionView>,
    /// The engine keeps what companions found apart (cap `companion_found`): their open
    /// questions need the user like approvals.
    found_cap: bool,
    /// The engine counts open questions itself (cap `companion_questions`, 13.28+), knowing
    /// those set aside with "Not now"; then `found` only says which chat to open.
    questions_cap: bool,
    /// What each companion found (its questions among them), and those asked for since it
    /// last may have changed.
    found: BTreeMap<String, Vec<byob_protocol::companions::ActivityItem>>,
    found_asked: std::collections::BTreeSet<String>,
}

/// The window's colors as the tray menu's.
fn look_of(ctx: &egui::Context) -> tray::Look {
    let v = ctx.global_style().visuals.clone();
    let rgb = |c: egui::Color32| [c.r(), c.g(), c.b()];
    tray::Look {
        bg: rgb(v.window_fill),
        fg: rgb(v.text_color()),
        hover_bg: rgb(v.widgets.hovered.weak_bg_fill),
        hover_fg: rgb(v.widgets.hovered.fg_stroke.color),
        border: rgb(v.window_stroke.color),
    }
}

/// What a close of the window does now: hide it (byob goes on) or quit. `on`: a routine is
/// on, or a companion is awake (When routines are on keeps byob for them too).
pub fn hides_on_close(keep: KeepRunning, on: bool) -> bool {
    keep.hides_on_close(on)
}

/// Which "byob is still running" notifications were shown already (kept with the window's state).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Told {
    /// The one that says it's in the tray.
    #[serde(default)]
    pub tray: bool,
    /// The one that says how to get the window back without a tray.
    #[serde(default)]
    pub no_tray: bool,
}

impl Told {
    pub const STORAGE_KEY: &'static str = "byob.background.told";
}

const TITLE: &str = "byob is still running";
const IN_TRAY: &str = "It keeps working in the background. Open it again from its icon in the tray, or quit it there.";
const NO_TRAY: &str = "It keeps working in the background. To get its window back, open byob again. To quit, press Ctrl+Q in its window.";

/// The window's side of running in the background (see the module docs). Outlives each
/// window: where windows can't hide, byob goes on between them.
pub struct Background {
    bus: Bus,
    rx: Receiver<Event>,
    /// Off for scripted runs: closing quits, no tray, no notifications.
    enabled: bool,
    /// `--background`: hide the window at the first frame (if closing would hide it too).
    start_hidden: bool,
    /// This window can be hidden (not on Wayland): else it's closed and byob waits for a Show.
    can_hide: bool,
    hidden: bool,
    /// The window is closing to the background (where it can't hide): let the close through.
    closing_to_background: bool,
    /// Quit byob was chosen: let the close through.
    quitting: bool,
    tray: Option<tray::Tray>,
    /// A tray host shows the icon.
    tray_up: bool,
    /// The tray couldn't be made; not tried again until closing stops hiding.
    tray_failed: bool,
    notifier: Box<dyn Notify>,
    engine: EngineLink,
    /// A clicked notification's chat, to open in the next window's logic.
    open_chat: Option<String>,
    told: Told,
    /// The window's colors, for the menu the X11 tray draws.
    look: tray::Look,
    /// Companions' notes held during their quiet hours, by companion.
    held: BTreeMap<String, Vec<notify::Note>>,
    /// A minute's tick runs (started when the first note is held).
    ticking: bool,
    /// The time (tests set it).
    clock: Box<dyn Fn() -> DateTime<Utc>>,
}

/// What the window has to do about an event.
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Show,
    Quit,
}

impl Background {
    pub fn new(bus: Bus, rx: Receiver<Event>, enabled: bool, start_hidden: bool) -> Self {
        let notifier = Box::new(notify::Notifier::new(bus.clone()));
        Self {
            bus,
            rx,
            enabled,
            start_hidden,
            can_hide: true,
            hidden: false,
            closing_to_background: false,
            quitting: false,
            tray: None,
            tray_up: false,
            tray_failed: false,
            notifier,
            engine: EngineLink::default(),
            open_chat: None,
            told: Told::default(),
            look: tray::Look::default(),
            held: BTreeMap::new(),
            ticking: false,
            clock: Box::new(Utc::now),
        }
    }

    /// Give the background a connection of its own to the engine (`engine.connect` with
    /// [`Bus::engine_waker`]): it says hello, wanting only routines and companions, and views
    /// no chat.
    pub fn connect(&mut self, mut conn: Box<dyn Connection>) {
        if !self.enabled {
            return;
        }
        let ClientMsg::Hello { protocol, minor, .. } = ClientMsg::hello("background") else { return };
        let caps = vec![
            byob_protocol::routines::CAP_ROUTINES.to_owned(),
            byob_protocol::companions::CAP_COMPANIONS.to_owned(),
            byob_protocol::companions::CAP_COMPANION_FOUND.to_owned(),
            byob_protocol::companions::CAP_COMPANION_QUESTIONS.to_owned(),
        ];
        conn.send(ClientMsg::Hello { protocol, minor, client: "background".into(), caps });
        conn.send(ClientMsg::NewChat { workspace: None });
        self.engine.conn = Some(conn);
        self.drain();
    }

    /// The companion `id`, as the engine last said.
    fn companion(&self, id: &str) -> Option<&CompanionView> {
        self.engine.companions.iter().find(|v| v.companion.id == id)
    }

    /// The newest question companion `id` asked that's still open, if the engine said.
    fn asking(&self, id: &str) -> Option<&byob_protocol::companions::ActivityItem> {
        let now = (self.clock)().timestamp_millis();
        self.engine.found.get(id)?.iter().find(|i| byob_protocol::companions::open_question(i, now))
    }

    /// Whether any companion is awake (it may wake on its own while byob runs).
    fn companions_awake(&self) -> bool {
        self.engine.companions.iter().any(|v| v.companion.awake)
    }

    /// Take what the engine sent the background's connection.
    fn drain(&mut self) {
        let mut notes = Vec::new();
        let Some(conn) = &mut self.engine.conn else { return };
        let mut events = Vec::new();
        while let Some(msg) = conn.try_recv() {
            match msg {
                ServerMsg::Welcome(w) => {
                    // A new connection: what each found is asked for again.
                    self.engine.found_cap = w.caps.iter().any(|c| c == byob_protocol::companions::CAP_COMPANION_FOUND);
                    self.engine.questions_cap = w.caps.iter().any(|c| c == byob_protocol::companions::CAP_COMPANION_QUESTIONS);
                    self.engine.found_asked.clear();
                }
                ServerMsg::State(s) => self.engine.paused = s.routines_paused.unwrap_or(false),
                ServerMsg::Routines { items } => {
                    self.bus.set_routines(&items);
                    self.engine.routines = items;
                }
                ServerMsg::Companions { items, .. } => {
                    // One that started or ended a reply may have asked something, or had its
                    // question answered: what it found is asked for again.
                    for v in &items {
                        let was = self.engine.companions.iter().find(|o| o.companion.id == v.companion.id).map(|o| (o.state.status, o.state.chat.clone()));
                        if was.is_some_and(|w| w != (v.state.status, v.state.chat.clone())) {
                            self.engine.found_asked.remove(&v.companion.id);
                        }
                    }
                    self.engine.found.retain(|id, _| items.iter().any(|v| v.companion.id == *id));
                    self.bus.set_companions(&items);
                    self.engine.companions = items;
                }
                ServerMsg::CompanionFound { companion, items } => {
                    self.engine.found.insert(companion, items);
                }
                ServerMsg::RoutineEvent { routine, name, chat, kind, title, body } => events.push((routine, name, chat, kind, title, body)),
                ServerMsg::CompanionEvent { companion, name, chat, kind, title, body, step } => {
                    self.engine.found_asked.remove(&companion);
                    let Some(note) = companion_note(kind, &name, &title, &body, chat.as_deref(), step) else { continue };
                    notes.push((Some((companion, kind)), note));
                }
                _ => {}
            }
        }
        // What each found (its questions), where not asked for yet or it may have changed.
        if self.engine.found_cap {
            let ids: Vec<String> = self.engine.companions.iter().map(|v| v.companion.id.clone()).filter(|id| !self.engine.found_asked.contains(id)).collect();
            for id in ids {
                self.engine.found_asked.insert(id.clone());
                conn.send(ClientMsg::ListCompanionFound { id });
            }
        }
        for (routine, name, chat, kind, title, body) in events {
            // A companion's watch: what its companion tells too (CompanionEvent: a run's approval,
            // report or failure) isn't shown twice. A run that couldn't start (no chat) and
            // "nothing new" (Tell me: Always) only the routine tells.
            let owner = self.engine.routines.iter().find(|v| v.routine.id == routine).and_then(|v| v.routine.companion.clone());
            let told_by_companion = chat.is_some()
                && matches!(kind, RoutineEventKind::Waiting | RoutineEventKind::Reported | RoutineEventKind::Failed)
                && !(kind == RoutineEventKind::Reported && title == format!("{name}: nothing new"));
            if told_by_companion && owner.is_some_and(|c| self.companion(&c).is_some()) {
                continue;
            }
            let (title, body) = note_for(kind, &name, &title, &body);
            notes.push((None, notify::Note { title, body, action: chat, buttons: Vec::new() }));
        }
        for (from, note) in notes {
            match from {
                Some((companion, kind)) => self.companion_notify(&companion, kind, note),
                None => self.notify_note(note),
            }
        }
        self.flush_quiet();
    }

    /// A companion's note: shown, or held during its quiet hours (a digest, a message, an
    /// approval: the tray's dot says something waits).
    fn companion_notify(&mut self, id: &str, kind: CompanionEventKind, note: notify::Note) {
        let now = (self.clock)();
        let quiet = self.companion(id).is_some_and(|v| quiet_now(v, now));
        let holds = matches!(kind, CompanionEventKind::Reported | CompanionEventKind::Message | CompanionEventKind::Waiting);
        if !(quiet && holds) {
            return self.notify_note(note);
        }
        self.held.entry(id.to_owned()).or_default().push(note);
        if !std::mem::replace(&mut self.ticking, true) {
            let bus = self.bus.clone();
            let started = std::thread::Builder::new().name("byob-quiet".into()).spawn(move || {
                loop {
                    std::thread::sleep(std::time::Duration::from_secs(60));
                    bus.send(Event::Tick);
                }
            });
            if let Err(e) = started {
                log::warn!("held notifications show when something else happens: {e}");
            }
        }
    }

    /// Companions whose quiet hours are over: what was held, as one summary each
    /// ("Wren: 2 updates"); its click opens the latest chat.
    fn flush_quiet(&mut self) {
        if self.held.is_empty() {
            return;
        }
        let now = (self.clock)();
        let over: Vec<String> = self.held.keys().filter(|id| !self.companion(id).is_some_and(|v| quiet_now(v, now))).cloned().collect();
        for id in over {
            let Some(notes) = self.held.remove(&id).filter(|n| !n.is_empty()) else { continue };
            let name = self.companion(&id).map_or_else(|| id.clone(), |v| v.companion.name.clone());
            let n = notes.len();
            let title = format!("{name}: {n} {}", if n == 1 { "update" } else { "updates" });
            let body = short(&notes.iter().map(|x| x.title.trim_start_matches(&format!("{name}: ")).to_owned()).collect::<Vec<_>>().join(" · "), 300);
            let action = notes.iter().rev().find_map(|x| x.action.clone()).or_else(|| self.companion(&id).and_then(|v| v.companion.home.clone()));
            self.notify_note(notify::Note { title, body, action, buttons: Vec::new() });
        }
    }

    /// Show a notification; clicking it shows the window, and the app gets its action back
    /// ([`Event::Clicked`]); a button's id comes back instead.
    fn notify_note(&mut self, note: notify::Note) {
        if self.enabled {
            self.notifier.notify_note(note);
        }
    }

    fn tell_engine(&mut self, msg: ClientMsg) {
        match &mut self.engine.conn {
            Some(conn) => conn.send(msg),
            None => log::info!("no engine connection for {msg:?}"),
        }
    }

    /// A window opened: wake it for events; `can_hide`: it can be hidden (not on Wayland);
    /// `told`: the notifications its saved state says were shown.
    pub fn attach(&mut self, ctx: &egui::Context, can_hide: bool, told: Told) {
        self.bus.attach(ctx);
        if !can_hide {
            log::info!("this window can't be hidden (Wayland): closing it to the background closes it");
        }
        self.can_hide = can_hide;
        self.told = Told { tray: self.told.tray || told.tray, no_tray: self.told.no_tray || told.no_tray };
    }

    pub fn told(&self) -> Told {
        self.told
    }

    fn menu(&self) -> tray::Menu {
        let routines = self.engine.routines.iter().map(|v| tray::Routine { id: v.routine.id.clone(), label: v.routine.name.clone() }).collect();
        let companions: Vec<tray::TrayCompanion> = self
            .engine
            .companions
            .iter()
            .map(|v| tray::TrayCompanion {
                id: v.companion.id.clone(),
                name: v.companion.name.clone(),
                status: if v.companion.awake { v.state.status } else { CompanionStatus::Asleep },
                // Approvals and the questions it asked you alike: the engine counts them
                // (cap `companion_questions`, which also knows "Not now"); before it, what it found.
                waiting: v.state.waiting.saturating_add(v.state.questions),
                asking: !self.engine.questions_cap && self.asking(&v.companion.id).is_some(),
                doing: v.work.as_ref().and_then(|w| w.doing.clone()),
            })
            .collect();
        let attention = self.engine.routines.iter().any(|v| v.last_run.as_ref().is_some_and(|r| r.status == RunStatus::Waiting))
            || companions.iter().any(|c| c.waiting > 0 || c.asking)
            || !self.held.is_empty();
        tray::Menu { routines, paused: self.engine.paused, attention, companions, look: self.look }
    }

    /// Every frame, and while the window is hidden whenever something wakes it.
    pub fn logic(&mut self, ctx: &egui::Context, ui: &mut ByobApp) {
        if !self.enabled {
            return;
        }
        // The engine's setting (until its state arrives, closing quits).
        self.look = look_of(ctx);
        let keep = ui.keep_running();
        let hides = keep.is_some_and(|k| hides_on_close(k, routines_on(ui) || self.companions_awake()));
        self.keep_tray(hides);
        if keep.is_some() && std::mem::take(&mut self.start_hidden) && hides {
            self.hide(ctx);
        }
        while let Ok(event) = self.rx.try_recv() {
            match self.apply(event) {
                Some(Action::Show) => self.show(ctx),
                Some(Action::Quit) => self.quit(ctx),
                None => {}
            }
        }
        // A notification about a run was clicked: its chat.
        if let Some(chat) = self.open_chat.take() {
            ui.open_chat(&chat);
        }
        if ctx.input_mut(|i| i.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, egui::Key::Q))) {
            self.quit(ctx);
        }
        if ctx.input(|i| i.viewport().close_requested()) && !self.quitting && !self.closing_to_background && hides {
            if self.can_hide {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            self.hide(ctx);
            self.tell_once();
        }
        self.update_menu();
    }

    /// After the window closed: `true` if it closed to the background (where windows can't
    /// hide) and something asked for it again; `false`: quit.
    pub fn wait_to_reopen(&mut self) -> bool {
        self.bus.detach();
        if self.quitting || !std::mem::take(&mut self.closing_to_background) {
            return false;
        }
        log::info!("window closed; byob keeps running until it's opened again or quit");
        while let Ok(event) = self.rx.recv() {
            match self.apply(event) {
                Some(Action::Show) => {
                    self.hidden = false;
                    return true;
                }
                Some(Action::Quit) => return false,
                None => self.update_menu(),
            }
        }
        false
    }

    fn update_menu(&mut self) {
        let menu = self.menu();
        if let Some(t) = &mut self.tray {
            t.set_menu(menu);
        }
    }

    /// The tray is up while closing hides the window.
    fn keep_tray(&mut self, hides: bool) {
        if !hides {
            if self.tray.take().is_some() {
                log::info!("closing quits byob again: tray icon down");
            }
            (self.tray_up, self.tray_failed) = (false, false);
            return;
        }
        if self.tray.is_none() && !self.tray_failed {
            match tray::Tray::start(&self.bus, self.menu()) {
                Ok(t) => self.tray = Some(t),
                Err(e) => {
                    log::info!("no tray icon: {e}");
                    self.tray_failed = true;
                }
            }
        }
    }

    /// Take in an event; what the window should do about it.
    fn apply(&mut self, event: Event) -> Option<Action> {
        match event {
            Event::Show => Some(Action::Show),
            Event::Clicked(action) => {
                // An approval's Allow or Deny: answered, nothing to open.
                if let Some(msg) = notify::parse_action(&action) {
                    self.tell_engine(msg);
                    return None;
                }
                // A run's notification: open its chat.
                if !action.is_empty() {
                    self.open_chat = Some(action);
                }
                Some(Action::Show)
            }
            Event::CheckIn(id) => {
                self.tell_engine(ClientMsg::WakeCompanion { id, text: String::new() });
                None
            }
            Event::Talk(id) => {
                self.open_chat = self.companion(&id).and_then(|v| v.companion.home.clone());
                Some(Action::Show)
            }
            Event::ToggleAwake(id) => {
                let awake = !self.companion(&id).is_some_and(|v| v.companion.awake);
                if let Some(v) = self.engine.companions.iter_mut().find(|v| v.companion.id == id) {
                    v.companion.awake = awake;
                }
                self.tell_engine(ClientMsg::SetCompanionAwake { id, awake });
                None
            }
            Event::OpenWaiting => {
                // A step to allow first; else the chat a question was asked in (its home chat
                // when what it found hasn't come yet).
                let companions = &self.engine.companions;
                self.open_chat = companions.iter().filter(|v| v.state.waiting > 0).find_map(|v| v.state.chat.clone()).or_else(|| {
                    companions
                        .iter()
                        .filter(|v| v.state.questions > 0 || self.asking(&v.companion.id).is_some())
                        .find_map(|v| self.asking(&v.companion.id).and_then(|q| q.chat.clone()).or_else(|| v.companion.home.clone()))
                });
                Some(Action::Show)
            }
            Event::Tick => {
                self.flush_quiet();
                None
            }
            Event::Quit => Some(Action::Quit),
            Event::TogglePause => {
                let paused = !self.engine.paused;
                self.engine.paused = paused;
                self.tell_engine(ClientMsg::PauseRoutines { paused });
                None
            }
            Event::Run(id) => {
                self.tell_engine(ClientMsg::RunRoutine { id });
                None
            }
            Event::Engine => {
                self.drain();
                None
            }
            Event::TrayHost(up) => {
                self.tray_up = up;
                None
            }
        }
    }

    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        ctx.request_repaint();
    }

    fn hide(&mut self, ctx: &egui::Context) {
        self.hidden = true;
        if self.can_hide {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            log::info!("window hidden; byob keeps running");
        } else {
            // Closed instead; [`Self::wait_to_reopen`] takes over.
            self.closing_to_background = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            ctx.request_repaint();
        }
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.hidden = false;
        ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        ctx.request_repaint();
    }

    /// The first time the window hides (with a tray, and without one), say where byob went.
    fn tell_once(&mut self) {
        let (seen, body) = if self.tray_up { (&mut self.told.tray, IN_TRAY) } else { (&mut self.told.no_tray, NO_TRAY) };
        if !std::mem::replace(seen, true) {
            self.notifier.notify(TITLE, body, None);
        }
    }

    #[cfg(test)]
    fn is_hidden(&self) -> bool {
        self.hidden
    }
}

/// What the settings screen asks of this computer: the login entry (its presence is the
/// setting). Keep running in the background is the engine's (`ClientMsg::SetKeepRunning`).
pub struct DesktopHost {
    login: Option<bool>,
}

impl DesktopHost {
    pub fn new() -> Self {
        Self { login: autostart::enabled() }
    }
}

impl byob_ui_egui::desktop::Desktop for DesktopHost {
    fn start_at_login(&self) -> Option<bool> {
        self.login
    }

    fn set_start_at_login(&mut self, on: bool) -> Result<(), String> {
        let done = autostart::set(on);
        self.login = autostart::enabled();
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn closing_hides_by_the_setting_and_routines() {
        assert!(hides_on_close(KeepRunning::default(), false), "closing hides to the tray by default");
        assert!(!hides_on_close(KeepRunning::WhenRoutines, false));
        assert!(hides_on_close(KeepRunning::WhenRoutines, true));
        assert!(hides_on_close(KeepRunning::Always, false));
        assert!(!hides_on_close(KeepRunning::Never, true));
    }

    /// A connection whose messages tests queue and whose sends they read.
    #[derive(Clone, Default)]
    struct Fake {
        inbox: Arc<Mutex<Vec<ServerMsg>>>,
        sent: Arc<Mutex<Vec<ClientMsg>>>,
    }

    impl Connection for Fake {
        fn send(&mut self, msg: ClientMsg) {
            self.sent.lock().unwrap().push(msg);
        }
        fn try_recv(&mut self) -> Option<ServerMsg> {
            let mut q = self.inbox.lock().unwrap();
            (!q.is_empty()).then(|| q.remove(0))
        }
    }

    /// A window whose engine says `keep`.
    fn app(keep: KeepRunning) -> ByobApp {
        app_on(keep, false, Fake::default())
    }

    /// A window whose engine says `keep` and whether routines are on, on `fake`.
    fn app_on(keep: KeepRunning, routines_active: bool, fake: Fake) -> ByobApp {
        let state = byob_protocol::EngineState { keep_running: Some(keep), routines_active, onboarded: true, ..Default::default() };
        fake.inbox.lock().unwrap().push(ServerMsg::State(state));
        let mut ui = ByobApp::new(Box::new(fake), "test");
        ui.set_desktop(Box::new(DesktopHost { login: None }));
        ui.logic(&egui::Context::default());
        assert_eq!(ui.keep_running(), Some(keep));
        ui
    }

    /// One logic pass, with a close request from the window manager if `close`.
    fn pass(ctx: &egui::Context, bg: &mut Background, ui: &mut ByobApp, close: bool) -> Vec<egui::ViewportCommand> {
        let mut input = egui::RawInput::default();
        if close {
            input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
        }
        let out = ctx.run_logic(&input, |ctx| bg.logic(ctx, ui));
        out.viewport_commands.get(&egui::ViewportId::ROOT).cloned().unwrap_or_default()
    }

    #[test]
    fn with_always_a_close_hides_and_quit_lets_it_through() {
        let ctx = egui::Context::default();
        let (bus, rx) = Bus::new();
        // Enabled, but a tray here would go on the test machine's session bus: say it failed.
        let mut bg = Background::new(bus.clone(), rx, true, false);
        bg.told = Told { tray: true, no_tray: true };
        bg.tray_failed = true;
        let mut ui = app(KeepRunning::Always);
        let cmds = pass(&ctx, &mut bg, &mut ui, true);
        assert!(cmds.contains(&egui::ViewportCommand::CancelClose) && cmds.contains(&egui::ViewportCommand::Visible(false)), "{cmds:?}");
        assert!(bg.is_hidden());
        bus.send(Event::Show);
        let cmds = pass(&ctx, &mut bg, &mut ui, false);
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)) && cmds.contains(&egui::ViewportCommand::Focus), "{cmds:?}");
        assert!(!bg.is_hidden());
        bus.send(Event::Quit);
        let cmds = pass(&ctx, &mut bg, &mut ui, false);
        assert!(cmds.contains(&egui::ViewportCommand::Close), "{cmds:?}");
        let cmds = pass(&ctx, &mut bg, &mut ui, true);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose), "quitting: {cmds:?}");
    }

    #[test]
    fn otherwise_a_close_quits() {
        let ctx = egui::Context::default();
        for (keep, enabled) in [(KeepRunning::Never, true), (KeepRunning::WhenRoutines, true), (KeepRunning::Always, false)] {
            let (bus, rx) = Bus::new();
            let mut bg = Background::new(bus, rx, enabled, true);
            let cmds = pass(&ctx, &mut bg, &mut app(keep), true);
            assert!(cmds.is_empty(), "{keep:?} enabled {enabled}: {cmds:?}");
            assert!(!bg.is_hidden() && bg.tray.is_none());
        }
    }

    #[test]
    fn where_windows_cant_hide_a_close_goes_through_and_byob_waits_for_show() {
        let ctx = egui::Context::default();
        let (bus, rx) = Bus::new();
        let mut bg = Background::new(bus.clone(), rx, true, false);
        bg.attach(&ctx, false, Told { tray: true, no_tray: true });
        bg.tray_failed = true;
        let mut ui = app(KeepRunning::Always);
        let cmds = pass(&ctx, &mut bg, &mut ui, true);
        assert!(!cmds.contains(&egui::ViewportCommand::CancelClose), "{cmds:?}");
        // The window is gone; a Show (from another thread) opens a new one.
        let sender = bus.clone();
        let t = std::thread::spawn(move || {
            sender.send(Event::TogglePause);
            sender.send(Event::Show);
        });
        assert!(bg.wait_to_reopen());
        t.join().unwrap();
        assert!(bg.engine.paused, "events between windows still count");
        // Quit while closed: no new window.
        bg.attach(&ctx, false, Told::default());
        pass(&ctx, &mut bg, &mut ui, true);
        bus.send(Event::Quit);
        assert!(!bg.wait_to_reopen());
        // A close that quits (Never) doesn't wait.
        let (bus, rx) = Bus::new();
        let mut never = Background::new(bus, rx, true, false);
        never.attach(&ctx, false, Told::default());
        pass(&ctx, &mut never, &mut app(KeepRunning::Never), true);
        assert!(!never.wait_to_reopen());
    }

    #[test]
    fn starting_in_the_background_hides_the_window_once() {
        let ctx = egui::Context::default();
        let (bus, rx) = Bus::new();
        let mut bg = Background::new(bus, rx, true, true);
        bg.tray_failed = true;
        let mut ui = app(KeepRunning::Always);
        assert!(pass(&ctx, &mut bg, &mut ui, false).contains(&egui::ViewportCommand::Visible(false)));
        assert!(pass(&ctx, &mut bg, &mut ui, false).is_empty());
        assert_eq!(bg.told(), Told::default(), "starting hidden isn't news");
    }

    /// Notifications a test can read.
    #[derive(Clone, Default)]
    struct Shown(Arc<Mutex<Vec<(String, String, Option<String>)>>>);

    impl Notify for Shown {
        fn notify(&mut self, title: &str, body: &str, action: Option<&str>) {
            self.0.lock().unwrap().push((title.into(), body.into(), action.map(str::to_owned)));
        }
    }

    /// Notifications with their buttons.
    #[derive(Clone, Default)]
    struct Noted(Arc<Mutex<Vec<notify::Note>>>);

    impl Notify for Noted {
        fn notify(&mut self, title: &str, body: &str, action: Option<&str>) {
            self.notify_note(notify::Note { title: title.into(), body: body.into(), action: action.map(str::to_owned), buttons: Vec::new() });
        }
        fn notify_note(&mut self, note: notify::Note) {
            self.0.lock().unwrap().push(note);
        }
    }

    /// Wren, `waiting` approvals, in its quiet hours until `quiet_until` (as the engine says).
    fn wren(waiting: u32, quiet_until: Option<i64>) -> CompanionView {
        use byob_protocol::companions::Companion;
        CompanionView {
            companion: Companion { id: "wren".into(), name: "Wren".into(), home: Some("home-1".into()), quiet: None, ..Companion::default() },
            state: byob_protocol::CompanionState {
                quiet_until,
                status: if waiting > 0 { CompanionStatus::Waiting } else { CompanionStatus::Idle },
                waiting,
                chat: (waiting > 0).then(|| "work-1".to_owned()),
                ..Default::default()
            },
            routines: Vec::new(),
            agenda: Vec::new(),
            work: None,
        }
    }

    /// Regression: a question a companion asked made it "waiting for you" on its page, but
    /// the tray said nothing of it, and "waiting for you" opened nothing.
    #[test]
    fn a_question_it_asked_needs_you_in_the_tray() {
        let ctx = egui::Context::default();
        let (mut bg, bus, engine, _shown) = linked("2026-11-24 12:00");
        let mut v = wren(0, None);
        v.state.status = CompanionStatus::Waiting;
        v.state.questions = 2;
        engine.inbox.lock().unwrap().extend([ServerMsg::Companions { items: vec![v], rooms: Vec::new() }]);
        bus.send(Event::Engine);
        let window = Fake::default();
        let mut ui = app_on(KeepRunning::Always, false, window.clone());
        pass(&ctx, &mut bg, &mut ui, false);
        let menu = bg.menu();
        assert_eq!(menu.companions[0].label(), "Wren · needs you (2)");
        assert_eq!(menu.waiting_label().as_deref(), Some("2 waiting for you"));
        assert!(menu.attention);
        bus.send(Event::OpenWaiting);
        pass(&ctx, &mut bg, &mut ui, false);
        let opened: Vec<ClientMsg> = window.sent.lock().unwrap().iter().filter(|m| matches!(m, ClientMsg::OpenChat { .. })).cloned().collect();
        assert_eq!(opened, vec![ClientMsg::OpenChat { id: "home-1".into() }], "its home chat, where it asked");
    }

    fn waiting_event(step: u64) -> ServerMsg {
        ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "Wren".into(),
            chat: Some("work-1".into()),
            kind: CompanionEventKind::Waiting,
            title: "Wren is waiting for you".into(),
            body: "Send an email to the club".into(),
            step: Some(step),
        }
    }

    fn digest(title: &str) -> ServerMsg {
        ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "Wren".into(),
            chat: Some("work-2".into()),
            kind: CompanionEventKind::Reported,
            title: title.into(),
            body: "**RSVP** sent.".into(),
            step: None,
        }
    }

    /// A background with a fake engine and recorded notifications, at `now`.
    fn linked(now: &'static str) -> (Background, Bus, Fake, Noted) {
        let (bus, rx) = Bus::new();
        let mut bg = Background::new(bus.clone(), rx, true, false);
        bg.tray_failed = true;
        let shown = Noted::default();
        bg.notifier = Box::new(shown.clone());
        let at = chrono::NaiveDateTime::parse_from_str(now, "%Y-%m-%d %H:%M").unwrap().and_utc();
        bg.clock = Box::new(move || at);
        let engine = Fake::default();
        bg.connect(Box::new(engine.clone()));
        (bg, bus, engine, shown)
    }

    /// A companion's approval is a notification with Allow and Deny: Allow answers the step
    /// on the background link (the window isn't shown); its click opens the chat. A digest
    /// reads "Wren: <title>". The tray lists Wren and what waits; Talk opens its home chat,
    /// Check in now and Pause go to the engine; another launch's `wake wren` finds it.
    #[test]
    fn companion_events_are_notifications_with_buttons_and_the_tray_lists_them() {
        let ctx = egui::Context::default();
        let (mut bg, bus, engine, shown) = linked("2026-11-24 12:00");
        let hello = engine.sent.lock().unwrap().clone();
        assert!(
            matches!(&hello[0], ClientMsg::Hello { caps, .. } if caps == &["routines".to_owned(), "companions".to_owned(), "companion_found".to_owned(), "companion_questions".to_owned()]),
            "{hello:?}"
        );
        engine.inbox.lock().unwrap().extend([
            ServerMsg::Companions { items: vec![wren(1, None)], rooms: Vec::new() },
            waiting_event(42),
            digest("Club work day Sat 9:00"),
        ]);
        bus.send(Event::Engine);
        let window = Fake::default();
        let mut ui = app_on(KeepRunning::Always, false, window.clone());
        pass(&ctx, &mut bg, &mut ui, false);
        let notes = shown.0.lock().unwrap().clone();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert_eq!(
            (notes[0].title.as_str(), notes[0].body.as_str(), notes[0].action.as_deref()),
            ("Wren is waiting for you", "Send an email to the club", Some("work-1"))
        );
        assert_eq!(notes[0].buttons, vec![("approve:42:allow".to_owned(), "Allow".to_owned()), ("approve:42:deny".to_owned(), "Deny".to_owned())]);
        assert_eq!((notes[1].title.as_str(), notes[1].body.as_str()), ("Wren: Club work day Sat 9:00", "RSVP sent."));
        assert!(notes[1].buttons.is_empty());

        // Allow, from the notification: answered on the background link; no window.
        engine.sent.lock().unwrap().clear();
        bus.send(Event::Clicked(notes[0].buttons[0].0.clone()));
        let cmds = pass(&ctx, &mut bg, &mut ui, false);
        assert!(!cmds.contains(&egui::ViewportCommand::Visible(true)), "{cmds:?}");
        assert_eq!(*engine.sent.lock().unwrap(), vec![ClientMsg::Approve { step: 42, answer: byob_protocol::ApprovalAnswer::Allow }]);

        // The tray: Wren, one waiting, the dot.
        let menu = bg.menu();
        assert_eq!(
            menu.companions,
            vec![tray::TrayCompanion { id: "wren".into(), name: "Wren".into(), status: CompanionStatus::Waiting, waiting: 1, asking: false, doing: None }]
        );
        assert_eq!(menu.waiting_label().as_deref(), Some("1 waiting for you"));
        assert!(menu.attention);
        // "1 waiting for you" opens the chat that waits; Talk its home chat.
        window.sent.lock().unwrap().clear();
        bus.send(Event::OpenWaiting);
        pass(&ctx, &mut bg, &mut ui, false);
        bus.send(Event::Talk("wren".into()));
        pass(&ctx, &mut bg, &mut ui, false);
        let opened: Vec<ClientMsg> = window.sent.lock().unwrap().iter().filter(|m| matches!(m, ClientMsg::OpenChat { .. })).cloned().collect();
        assert_eq!(opened, vec![ClientMsg::OpenChat { id: "work-1".into() }, ClientMsg::OpenChat { id: "home-1".into() }]);
        // Check in now and Pause.
        engine.sent.lock().unwrap().clear();
        bus.send(Event::CheckIn("wren".into()));
        bus.send(Event::ToggleAwake("wren".into()));
        pass(&ctx, &mut bg, &mut ui, false);
        assert_eq!(
            *engine.sent.lock().unwrap(),
            vec![ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() }, ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false }]
        );
        assert_eq!(bg.menu().companions[0].status, CompanionStatus::Asleep, "paused: the menu offers Wake");
        assert_eq!(bus.find_companion("WREN"), Some("wren".into()));
        assert_eq!(bus.find_companion("robin"), None);
    }

    /// Regression: a question a companion asked you showed only on its page; the tray said
    /// nothing waited. Now it needs you like an approval: its label, "1 waiting for you"
    /// (opening the chat it asked in) and the dot, until the engine says you answered.
    #[test]
    fn an_open_question_needs_you_in_the_tray() {
        let ctx = egui::Context::default();
        let (mut bg, bus, engine, _shown) = linked("2026-11-24 12:00");
        let now = chrono::NaiveDateTime::parse_from_str("2026-11-24 12:00", "%Y-%m-%d %H:%M").unwrap().and_utc().timestamp_millis();
        let mut welcome = byob_protocol::Welcome::current();
        welcome.caps = vec![byob_protocol::companions::CAP_COMPANIONS.into(), byob_protocol::companions::CAP_COMPANION_FOUND.into()];
        engine.inbox.lock().unwrap().extend([ServerMsg::Welcome(welcome), ServerMsg::Companions { items: vec![wren(0, None)], rooms: Vec::new() }]);
        bus.send(Event::Engine);
        let window = Fake::default();
        let mut ui = app_on(KeepRunning::Always, false, window.clone());
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(engine.sent.lock().unwrap().contains(&ClientMsg::ListCompanionFound { id: "wren".into() }), "what it found is asked for");
        assert!(!bg.menu().attention, "nothing yet");
        let question = byob_protocol::companions::ActivityItem {
            at: now - 60_000,
            kind: "question".into(),
            title: "Which spot for the shed?".into(),
            chat: Some("home-1".into()),
            ..Default::default()
        };
        engine.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![question.clone()] });
        bus.send(Event::Engine);
        pass(&ctx, &mut bg, &mut ui, false);
        let menu = bg.menu();
        assert!(menu.attention && menu.companions[0].asking);
        assert_eq!(menu.companions[0].label(), "Wren · needs you");
        assert_eq!(menu.waiting_label().as_deref(), Some("1 waiting for you"));
        window.sent.lock().unwrap().clear();
        bus.send(Event::OpenWaiting);
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(window.sent.lock().unwrap().contains(&ClientMsg::OpenChat { id: "home-1".into() }), "the chat it asked in");
        // You answered in its chat: it replied (its state moved), so it's asked again.
        engine.sent.lock().unwrap().clear();
        let mut busy = wren(0, None);
        busy.state.status = CompanionStatus::Working;
        engine.inbox.lock().unwrap().push(ServerMsg::Companions { items: vec![busy], rooms: Vec::new() });
        bus.send(Event::Engine);
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(engine.sent.lock().unwrap().contains(&ClientMsg::ListCompanionFound { id: "wren".into() }));
        let answered = byob_protocol::companions::ActivityItem { status: Some("answered".into()), ..question };
        engine.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![answered] });
        bus.send(Event::Engine);
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(!bg.menu().attention && bg.menu().waiting_label().is_none());
        // A new connection asks again (a question asked meanwhile isn't missed).
        engine.sent.lock().unwrap().clear();
        let mut welcome = byob_protocol::Welcome::current();
        welcome.caps = vec![byob_protocol::companions::CAP_COMPANIONS.into(), byob_protocol::companions::CAP_COMPANION_FOUND.into()];
        engine.inbox.lock().unwrap().push(ServerMsg::Welcome(welcome));
        bus.send(Event::Engine);
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(engine.sent.lock().unwrap().contains(&ClientMsg::ListCompanionFound { id: "wren".into() }), "asked again after a reconnect");
    }

    /// Regression (merging the engine's open-question count with the tray's own): with an
    /// engine that counts questions (cap `companion_questions`) the tray trusts its count, so
    /// a question set aside with "Not now" elsewhere no longer needs you here, and one it
    /// counts isn't counted twice.
    #[test]
    fn an_engine_that_counts_questions_is_trusted() {
        let ctx = egui::Context::default();
        let (mut bg, bus, engine, _shown) = linked("2026-11-24 12:00");
        let now = chrono::NaiveDateTime::parse_from_str("2026-11-24 12:00", "%Y-%m-%d %H:%M").unwrap().and_utc().timestamp_millis();
        let mut welcome = byob_protocol::Welcome::current();
        welcome.caps = vec![
            byob_protocol::companions::CAP_COMPANIONS.into(),
            byob_protocol::companions::CAP_COMPANION_FOUND.into(),
            byob_protocol::companions::CAP_COMPANION_QUESTIONS.into(),
        ];
        // A question the window doesn't know was set aside (an old found list): not counted.
        let question = byob_protocol::companions::ActivityItem {
            at: now - 60_000,
            kind: "question".into(),
            title: "Which spot for the shed?".into(),
            chat: Some("work-7".into()),
            ..Default::default()
        };
        engine.inbox.lock().unwrap().extend([
            ServerMsg::Welcome(welcome),
            ServerMsg::Companions { items: vec![wren(0, None)], rooms: Vec::new() },
            ServerMsg::CompanionFound { companion: "wren".into(), items: vec![question] },
        ]);
        bus.send(Event::Engine);
        let window = Fake::default();
        let mut ui = app_on(KeepRunning::Always, false, window.clone());
        pass(&ctx, &mut bg, &mut ui, false);
        let menu = bg.menu();
        assert!(!menu.attention && menu.waiting_label().is_none(), "the engine says none is open");
        // The engine counts it: once, and "waiting for you" opens the chat it was asked in.
        let mut v = wren(0, None);
        v.state.status = CompanionStatus::Waiting;
        v.state.questions = 1;
        engine.inbox.lock().unwrap().push(ServerMsg::Companions { items: vec![v], rooms: Vec::new() });
        bus.send(Event::Engine);
        pass(&ctx, &mut bg, &mut ui, false);
        let menu = bg.menu();
        assert_eq!(menu.waiting_label().as_deref(), Some("1 waiting for you"));
        assert_eq!(menu.companions[0].label(), "Wren · needs you");
        window.sent.lock().unwrap().clear();
        bus.send(Event::OpenWaiting);
        pass(&ctx, &mut bg, &mut ui, false);
        assert!(window.sent.lock().unwrap().contains(&ClientMsg::OpenChat { id: "work-7".into() }), "the chat it asked in");
    }

    /// In its quiet hours a companion's digests and approvals are held (the tray's dot says
    /// something waits) and show as one summary when the hours end; outside them they show at
    /// once. A watch's routine event isn't shown twice (its companion's event is).
    #[test]
    fn quiet_hours_hold_notes_and_show_one_summary_after() {
        // The engine says when its quiet hours end (the window doesn't work it out again).
        let quiet = chrono::NaiveDateTime::parse_from_str("2026-11-25 07:00", "%Y-%m-%d %H:%M").unwrap().and_utc().timestamp_millis();
        let (mut bg, _bus, engine, shown) = linked("2026-11-24 23:30");
        let watch = RoutineView {
            routine: byob_protocol::routines::Routine {
                id: "mail".into(),
                name: "Club mail".into(),
                companion: Some("wren".into()),
                instructions: "x".into(),
                ..Default::default()
            },
            ..Default::default()
        };
        engine.inbox.lock().unwrap().extend([
            ServerMsg::Companions { items: vec![wren(0, Some(quiet))], rooms: Vec::new() },
            ServerMsg::Routines { items: vec![watch] },
            digest("Frost tonight"),
            waiting_event(7),
            ServerMsg::RoutineEvent {
                routine: "mail".into(),
                name: "Club mail".into(),
                chat: Some("work-2".into()),
                kind: RoutineEventKind::Reported,
                title: "Frost tonight".into(),
                body: String::new(),
            },
        ]);
        bg.drain();
        assert!(shown.0.lock().unwrap().is_empty(), "held at night: {:?}", shown.0.lock().unwrap());
        assert!(bg.menu().attention, "the tray's dot says something waits");
        bg.apply(Event::Tick);
        assert!(shown.0.lock().unwrap().is_empty(), "still night");
        let morning = chrono::NaiveDateTime::parse_from_str("2026-11-25 07:01", "%Y-%m-%d %H:%M").unwrap().and_utc();
        bg.clock = Box::new(move || morning);
        bg.apply(Event::Tick);
        let notes = shown.0.lock().unwrap().clone();
        assert_eq!(notes.len(), 1, "one summary: {notes:?}");
        assert_eq!((notes[0].title.as_str(), notes[0].body.as_str()), ("Wren: 2 updates", "Frost tonight · Wren is waiting for you"));
        assert_eq!(notes[0].action.as_deref(), Some("work-1"), "opens the latest chat");
        assert!(!bg.menu().attention);
        // By day it shows at once.
        engine.inbox.lock().unwrap().push(digest("Sunny"));
        bg.drain();
        assert_eq!(shown.0.lock().unwrap().last().unwrap().title, "Wren: Sunny");
        // What only the watch's routine tells still shows: "nothing new" (Tell me: Always) and
        // a run that couldn't start (no chat; Wren never woke for it).
        let routine_event = |chat: Option<&str>, kind, title: &str| ServerMsg::RoutineEvent {
            routine: "mail".into(),
            name: "Club mail".into(),
            chat: chat.map(str::to_owned),
            kind,
            title: title.into(),
            body: String::new(),
        };
        engine.inbox.lock().unwrap().extend([
            routine_event(Some("work-3"), RoutineEventKind::Reported, "Club mail: nothing new"),
            routine_event(None, RoutineEventKind::Failed, "Club mail couldn't run"),
            routine_event(Some("work-4"), RoutineEventKind::Waiting, "Club mail is waiting for you"),
        ]);
        shown.0.lock().unwrap().clear();
        bg.drain();
        let titles: Vec<String> = shown.0.lock().unwrap().iter().map(|n| n.title.clone()).collect();
        assert_eq!(titles.len(), 2, "not the approval: Wren tells that one: {titles:?}");
        assert!(titles[0].contains("nothing new") && titles[1].contains("couldn't run"), "{titles:?}");
    }

    /// "When routines are on" keeps byob in the background while a companion is awake too.
    #[test]
    fn closing_hides_while_a_companion_is_awake() {
        let ctx = egui::Context::default();
        for (awake, hides) in [(true, true), (false, false)] {
            let (mut bg, _bus, engine, _shown) = linked("2026-11-24 12:00");
            bg.told = Told { tray: true, no_tray: true };
            let mut c = wren(0, None);
            c.companion.awake = awake;
            engine.inbox.lock().unwrap().push(ServerMsg::Companions { items: vec![c], rooms: Vec::new() });
            bg.drain();
            let mut ui = app_on(KeepRunning::WhenRoutines, false, Fake::default());
            let cmds = pass(&ctx, &mut bg, &mut ui, true);
            assert_eq!(cmds.contains(&egui::ViewportCommand::Visible(false)), hides, "awake: {awake}: {cmds:?}");
        }
    }

    fn loom(waiting: bool) -> RoutineView {
        let run = byob_protocol::routines::RunRecord { status: if waiting { RunStatus::Waiting } else { RunStatus::Quiet }, ..Default::default() };
        RoutineView {
            routine: byob_protocol::routines::Routine { id: "loom".into(), name: "Loom deals".into(), instructions: "x".into(), ..Default::default() },
            last_run: Some(run),
            ..Default::default()
        }
    }

    #[test]
    fn routine_events_read_plainly_as_notifications() {
        let n = |kind, title: &str, body: &str| note_for(kind, "Loom deals", title, body);
        assert_eq!(
            n(RoutineEventKind::Reported, "Schacht Wolf Pup 8S, 20% off", "$1,040 at The Woolery"),
            ("Loom deals: Schacht Wolf Pup 8S, 20% off".into(), "$1,040 at The Woolery".into())
        );
        assert_eq!(
            n(RoutineEventKind::Reported, "Paris: clear", "**Tonight:** partly cloudy,\n- low 2°C").1,
            "Tonight: partly cloudy, low 2°C",
            "a report's Markdown as its words"
        );
        assert_eq!(n(RoutineEventKind::Reported, "Loom deals: nothing new", "").0, "Loom deals: nothing new", "not named twice");
        assert_eq!(n(RoutineEventKind::Waiting, "Loom deals is waiting for you", "It wants to: send an email").0, "Loom deals is waiting for you");
        let (title, body) = n(RoutineEventKind::Failed, "Loom deals failed", &"the model server didn't answer ".repeat(20));
        assert_eq!(title, "Loom deals failed");
        assert!(body.chars().count() <= 200 && body.ends_with('…'), "a short error: {body}");
    }

    /// "When routines are on" follows the engine: closing hides only while one is on.
    #[test]
    fn closing_hides_while_the_engine_says_routines_are_on() {
        let ctx = egui::Context::default();
        for (on, hides) in [(true, true), (false, false)] {
            let (bus, rx) = Bus::new();
            let mut bg = Background::new(bus, rx, true, false);
            bg.told = Told { tray: true, no_tray: true };
            bg.tray_failed = true;
            let mut ui = app_on(KeepRunning::WhenRoutines, on, Fake::default());
            let cmds = pass(&ctx, &mut bg, &mut ui, true);
            assert_eq!(cmds.contains(&egui::ViewportCommand::Visible(false)), hides, "routines on: {on}: {cmds:?}");
        }
    }

    /// The background's own connection: it asks only for routines and views no chat; the
    /// tray lists the routines and calls out one waiting for you; events are notifications
    /// whose click opens the run's chat in the window; Run and Pause go to the engine; a
    /// second launch's `run <name>` finds the routine by name.
    #[test]
    fn the_background_link_feeds_the_tray_and_notifications() {
        let ctx = egui::Context::default();
        let (bus, rx) = Bus::new();
        let mut bg = Background::new(bus.clone(), rx, true, false);
        bg.tray_failed = true;
        let shown = Shown::default();
        bg.notifier = Box::new(shown.clone());
        let engine = Fake::default();
        bg.connect(Box::new(engine.clone()));
        let hello = engine.sent.lock().unwrap().clone();
        assert!(
            matches!(&hello[..], [ClientMsg::Hello { caps, .. }, ClientMsg::NewChat { workspace: None }] if caps == &["routines".to_owned(), "companions".to_owned(), "companion_found".to_owned(), "companion_questions".to_owned()]),
            "{hello:?}"
        );
        engine.inbox.lock().unwrap().extend([
            ServerMsg::Routines { items: vec![loom(true)] },
            ServerMsg::RoutineEvent {
                routine: "loom".into(),
                name: "Loom deals".into(),
                chat: Some("run-1".into()),
                kind: RoutineEventKind::Reported,
                title: "Schacht Wolf Pup 8S, 20% off".into(),
                body: "Until Sunday.".into(),
            },
        ]);
        bus.send(Event::Engine);
        let window = Fake::default();
        let mut ui = app_on(KeepRunning::Always, true, window.clone());
        pass(&ctx, &mut bg, &mut ui, false);
        let menu = bg.menu();
        assert_eq!(menu.routines, vec![tray::Routine { id: "loom".into(), label: "Loom deals".into() }]);
        assert!(menu.attention, "a run waits for you");
        assert_eq!(
            *shown.0.lock().unwrap(),
            vec![("Loom deals: Schacht Wolf Pup 8S, 20% off".to_owned(), "Until Sunday.".to_owned(), Some("run-1".to_owned()))]
        );
        // Its click opens the run's chat.
        window.sent.lock().unwrap().clear();
        bus.send(Event::Clicked("run-1".into()));
        let cmds = pass(&ctx, &mut bg, &mut ui, false);
        assert!(cmds.contains(&egui::ViewportCommand::Visible(true)));
        assert!(window.sent.lock().unwrap().contains(&ClientMsg::OpenChat { id: "run-1".into() }));
        // The tray's Run and Pause.
        engine.sent.lock().unwrap().clear();
        bus.send(Event::Run("loom".into()));
        bus.send(Event::TogglePause);
        pass(&ctx, &mut bg, &mut ui, false);
        assert_eq!(*engine.sent.lock().unwrap(), vec![ClientMsg::RunRoutine { id: "loom".into() }, ClientMsg::PauseRoutines { paused: true }]);
        assert!(bg.menu().paused);
        // Another launch's `run loom deals`.
        assert_eq!(bus.find_routine("loom deals"), Some("loom".into()));
        assert_eq!(bus.find_routine("loom"), Some("loom".into()));
        assert_eq!(bus.find_routine("weather"), None);
    }
}
