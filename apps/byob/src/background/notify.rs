//! Desktop notifications: `notify(title, body, action)`. Clicking one brings the window back
//! and hands its action id to the app ([`super::Event::Clicked`]), e.g. to open a chat. A
//! note may carry buttons ([`Note::buttons`]): a companion's approval has Allow and Deny,
//! whose ids ([`approve_action`]) answer the step without opening anything ([`parse_action`]).
//!
//! - Linux and the BSDs: `org.freedesktop.Notifications` over D-Bus (zbus 5, which byob has
//!   already; notify-rust is on zbus 6), with a `default` action whose `ActionInvoked`
//!   signal is the click, and the buttons as more actions.
//! - macOS and Windows: notify-rust, best effort (shown, without buttons; a click doesn't come
//!   back, so an approval is answered in byob).

use byob_protocol::{ApprovalAnswer, ClientMsg};

use super::Bus;

/// The prefix of a button that answers an approval: `approve:<step>:allow|deny`.
const APPROVE: &str = "approve:";

/// The id of the button that answers approval `step` (`allow`, or deny).
pub fn approve_action(step: u64, allow: bool) -> String {
    format!("{APPROVE}{step}:{}", if allow { "allow" } else { "deny" })
}

/// What a notification button's id asks of the engine (an approval's Allow or Deny); `None`
/// for any other action (a chat to open).
pub fn parse_action(id: &str) -> Option<ClientMsg> {
    let (step, answer) = id.strip_prefix(APPROVE)?.split_once(':')?;
    let step = step.parse::<u64>().ok()?;
    let answer = match answer {
        "allow" => ApprovalAnswer::Allow,
        "deny" => ApprovalAnswer::Deny,
        _ => return None,
    };
    Some(ClientMsg::Approve { step, answer })
}

/// Sends notifications; set up on first use, so a byob that never notifies never connects.
pub struct Notifier {
    bus: Bus,
    #[cfg(all(unix, not(target_os = "macos")))]
    worker: Option<std::sync::mpsc::Sender<Note>>,
}

/// One notification.
#[derive(Debug, Clone)]
pub struct Note {
    pub title: String,
    pub body: String,
    /// What a click means to the app (`None`: just show the window).
    pub action: Option<String>,
    /// Buttons (id, label), where the desktop shows them (Linux): their id comes back as the
    /// action instead.
    pub buttons: Vec<(String, String)>,
}

impl Notifier {
    pub fn new(bus: Bus) -> Self {
        Self {
            bus,
            #[cfg(all(unix, not(target_os = "macos")))]
            worker: None,
        }
    }

    /// Show a notification (in the background: this never blocks or fails; problems are logged).
    pub fn notify(&mut self, title: &str, body: &str, action: Option<&str>) {
        let note = Note { title: title.to_owned(), body: body.to_owned(), action: action.map(str::to_owned), buttons: Vec::new() };
        self.send(note);
    }

    /// Show a notification with buttons.
    pub fn notify_note(&mut self, note: Note) {
        self.send(note);
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn send(&mut self, note: Note) {
        let worker = self.worker.get_or_insert_with(|| dbus::start(self.bus.clone()));
        if let Err(std::sync::mpsc::SendError(note)) = worker.send(note) {
            // The worker ended (no session bus?): try again once with a new one.
            let worker = dbus::start(self.bus.clone());
            let _ = worker.send(note);
            self.worker = Some(worker);
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn send(&mut self, note: Note) {
        let _ = &self.bus;
        let spawned = std::thread::Builder::new().name("byob-notify".into()).spawn(move || {
            let mut n = notify_rust::Notification::new();
            n.appname("byob").summary(&note.title).body(&note.body);
            #[cfg(target_os = "windows")]
            n.app_id(windows_app::id());
            let shown = n.show();
            if let Err(e) = shown {
                log::warn!("couldn't show a notification: {e}");
            }
        });
        if let Err(e) = spawned {
            log::warn!("couldn't show a notification: {e}");
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn send(&mut self, note: Note) {
        let _ = &self.bus;
        log::info!("notification (no notifications here): {}: {}", note.title, note.body);
    }
}

/// Windows shows a notification under the app its AppUserModelID names; without one of
/// byob's own, notify-rust sends them as Windows PowerShell. An unpackaged program's ID is
/// registered for the user under `HKCU\Software\Classes\AppUserModelId`, with the name shown.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows_app {
    /// byob's AppUserModelID.
    pub const ID: &str = "io.github.scronkfinkle.byob";

    /// `reg.exe` arguments that register [`ID`] as byob for this user.
    pub fn register_args() -> Vec<String> {
        let key = format!(r"HKCU\Software\Classes\AppUserModelId\{ID}");
        ["add", &key, "/v", "DisplayName", "/t", "REG_SZ", "/d", "byob", "/f"].map(str::to_owned).to_vec()
    }

    /// [`ID`], registered on first use (once per run; a failure is logged and the
    /// notification still goes out).
    #[cfg(target_os = "windows")]
    pub fn id() -> &'static str {
        static REGISTER: std::sync::Once = std::sync::Once::new();
        REGISTER.call_once(|| {
            use byob_types::process::NoWindow as _;
            match std::process::Command::new("reg").args(register_args()).no_window().output() {
                Ok(out) if out.status.success() => {}
                Ok(out) => log::warn!("couldn't register byob for notifications: {}", String::from_utf8_lossy(&out.stderr).trim()),
                Err(e) => log::warn!("couldn't register byob for notifications: {e}"),
            }
        });
        ID
    }

    #[cfg(test)]
    mod tests {
        /// Regression: on Windows notifications came from "Windows PowerShell".
        #[test]
        fn byob_registers_its_own_name_for_notifications() {
            assert_eq!(
                super::register_args(),
                ["add", r"HKCU\Software\Classes\AppUserModelId\io.github.scronkfinkle.byob", "/v", "DisplayName", "/t", "REG_SZ", "/d", "byob", "/f"]
            );
        }
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
mod dbus {
    use std::collections::HashMap;
    use std::sync::mpsc::{Receiver, Sender};
    use std::sync::{Arc, Mutex, PoisonError};

    use zbus::blocking::{Connection, MessageIterator};
    use zbus::zvariant::Value;

    use super::Note;
    use crate::background::{Bus, Event};

    const DEST: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";
    /// Clicks remembered for notifications still up, at most (the oldest are forgotten).
    const MAX_PENDING: usize = 64;

    /// Notification id → its action (`""`: none, just show the window) and its buttons' ids.
    type Pending = Arc<Mutex<HashMap<u32, (String, Vec<String>)>>>;

    /// A thread that sends notes; it listens for their clicks on another.
    pub fn start(bus: Bus) -> Sender<Note> {
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new().name("byob-notify".into()).spawn(move || {
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&bus, &rx)));
            match run {
                Ok(Err(e)) => log::warn!("notifications: {e}"),
                Err(_) => log::warn!("notifications stopped after a panic"),
                Ok(Ok(())) => {}
            }
        });
        if let Err(e) = spawned {
            log::warn!("couldn't start notifications: {e}");
        }
        tx
    }

    fn run(bus: &Bus, rx: &Receiver<Note>) -> Result<(), String> {
        let conn = Connection::session().map_err(|e| format!("no session bus: {e}"))?;
        let pending: Pending = Arc::default();
        listen(&conn, bus.clone(), pending.clone());
        for note in rx {
            let mut hints: HashMap<&str, Value> = HashMap::new();
            hints.insert("desktop-entry", Value::from("byob"));
            let mut actions: Vec<&str> = vec!["default", "Open byob"];
            for (id, label) in &note.buttons {
                actions.push(id);
                actions.push(label);
            }
            let reply =
                conn.call_method(Some(DEST), PATH, Some(DEST), "Notify", &("byob", 0u32, "", note.title.as_str(), note.body.as_str(), actions, hints, -1i32));
            match reply.and_then(|m| m.body().deserialize::<u32>()) {
                Ok(id) => {
                    let mut map = pending.lock().unwrap_or_else(PoisonError::into_inner);
                    if map.len() >= MAX_PENDING
                        && let Some(oldest) = map.keys().min().copied()
                    {
                        map.remove(&oldest);
                    }
                    let buttons = note.buttons.iter().map(|(id, _)| id.clone()).collect();
                    map.insert(id, (note.action.clone().unwrap_or_default(), buttons));
                }
                Err(e) => log::warn!("couldn't show a notification: {e}"),
            }
        }
        Ok(())
    }

    /// Clicks (`ActionInvoked`) and closes (`NotificationClosed`) of our notifications.
    fn listen(conn: &Connection, bus: Bus, pending: Pending) {
        for (member, clicked) in [("ActionInvoked", true), ("NotificationClosed", false)] {
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(DEST)
                .and_then(|b| b.member(member))
                .and_then(|b| b.path(PATH))
                .map(zbus::match_rule::Builder::build);
            let rule = match rule {
                Ok(r) => r,
                Err(e) => {
                    log::warn!("notification clicks won't open byob: {e}");
                    continue;
                }
            };
            let iter = match MessageIterator::for_match_rule(rule, conn, Some(16)) {
                Ok(i) => i,
                Err(e) => {
                    log::warn!("notification clicks won't open byob: {e}");
                    continue;
                }
            };
            let (bus, pending) = (bus.clone(), pending.clone());
            let spawned = std::thread::Builder::new().name("byob-notify-clicks".into()).spawn(move || {
                for msg in iter.flatten() {
                    let said = if clicked {
                        msg.body().deserialize::<(u32, String)>().ok()
                    } else {
                        msg.body().deserialize::<(u32, u32)>().ok().map(|(id, _reason)| (id, String::new()))
                    };
                    let Some((id, key)) = said else { continue };
                    let pending = pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                    if clicked && let Some((action, buttons)) = pending {
                        // One of its buttons (only those it was shown with), else the click.
                        let chosen = if buttons.contains(&key) { key } else { action };
                        bus.send(Event::Clicked(chosen));
                    }
                }
            });
            if let Err(e) = spawned {
                log::warn!("notification clicks won't open byob: {e}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A companion's approval notification: its Allow and Deny ids answer that step; nothing
    /// else (a chat id, a made-up answer) does.
    #[test]
    fn action_ids_parse_to_approve() {
        assert_eq!(parse_action(&approve_action(42, true)), Some(ClientMsg::Approve { step: 42, answer: ApprovalAnswer::Allow }));
        assert_eq!(parse_action(&approve_action(7, false)), Some(ClientMsg::Approve { step: 7, answer: ApprovalAnswer::Deny }));
        assert_eq!(approve_action(42, true), "approve:42:allow");
        for other in ["", "c-123", "approve:", "approve:x:allow", "approve:5:always", "approve:5", "approve:-1:deny"] {
            assert_eq!(parse_action(other), None, "{other:?}");
        }
    }
}
