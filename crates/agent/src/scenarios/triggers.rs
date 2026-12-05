//! The open plugin surface, end to end: a plugin's backend fires a trigger and the routines
//! waiting on it run (with what it sent as fenced data, never as instructions); only a
//! global or bundled copy may, at most 60 an hour, and a routine that's off (or routines
//! paused) doesn't start. A plugin that subscribed hears approvals waiting and answered
//! (a 12-hour timeout among them), a message rewritten, a reply undone and runs finishing.

use std::collections::BTreeMap;

use byob_plugins::Embedded;
use byob_plugins::native::{NativeBackend, NativeFactory, Outbox};
use byob_protocol::routines::{Routine, RoutineView, RunStatus, Trigger};
use byob_protocol::{ApprovalAnswer, Extensions, PluginInfo};
use byob_types::routine::RunCause;

use super::routines::{Time, daily};
use super::*;

/// The events the fake subscribes to from the start.
const EVENTS: [&str; 6] = ["run_finished", "approval_waiting", "approval_answered", "message_rewound", "undone", "turn_started"];

/// What a fake watcher plugin's backend saw, and its way to send byob messages.
#[derive(Clone, Default)]
pub(super) struct Watcher {
    events: Arc<Mutex<Vec<Value>>>,
    out: Arc<Mutex<Option<Outbox>>>,
}

struct FakeWatcher(Watcher);

impl NativeBackend for FakeWatcher {
    fn init(&mut self, _init: &Value, out: &Outbox) {
        *self.0.out.lock().unwrap() = Some(out.clone());
    }

    fn event(&mut self, event: &Value, _out: &Outbox) {
        self.0.events.lock().unwrap().push(event.clone());
    }

    fn request(&mut self, method: &str, _params: &Value, _out: &Outbox) -> Result<Value, String> {
        Err(format!("no {method}"))
    }
}

impl Watcher {
    fn factory(&self) -> NativeFactory {
        let me = self.clone();
        Arc::new(move || Box::new(FakeWatcher(me.clone())) as Box<dyn NativeBackend>)
    }

    fn manifest(id: &str) -> Value {
        json!({
            "id": id, "name": "Mail watch", "backend": {"native": id, "events": EVENTS},
            "triggers": [{"id": "new_mail", "title": "New mail arrives", "description": "When a message lands in the inbox"}, {"id": "probe"}]
        })
    }

    fn plugin(id: &str) -> Embedded {
        Embedded { id: id.into(), files: [("byob-plugin.json".to_owned(), Self::manifest(id).to_string())].into_iter().collect::<BTreeMap<_, _>>() }
    }

    /// The backend says `msg` (once it started).
    fn says(&self, msg: Value) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(out) = self.out.lock().unwrap().as_ref() {
                out.send(msg);
                return;
            }
            assert!(Instant::now() < deadline, "the plugin's backend never started");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn fire(&self, trigger: &str, params: Value) {
        self.says(json!({"type": "trigger", "trigger": trigger, "params": params}));
    }

    /// Wait for an event named `name` that `f` accepts.
    fn event(&self, name: &str, f: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            if let Some(e) = self.events.lock().unwrap().iter().find(|e| e["event"] == name && f(e)) {
                return e.clone();
            }
            assert!(Instant::now() < deadline, "no {name} event; the plugin heard {:?}", self.events.lock().unwrap());
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// byob on a clock the scenario moves, with the fake watcher bundled as `mailwatch`.
pub(super) fn world(time: &Time) -> (World, Watcher) {
    let watcher = Watcher::default();
    let (t, wt) = (time.clone(), watcher.clone());
    let w = World::with(move |c| {
        c.clock = t.clock();
        if let Some(plugins) = c.plugins.as_mut() {
            plugins.bundled.push(Watcher::plugin("mailwatch"));
            plugins.natives = std::mem::take(&mut plugins.natives).backend("mailwatch", wt.factory());
        }
    });
    (w, watcher)
}

pub(super) fn on_trigger(name: &str, plugin: &str, trigger: &str) -> Routine {
    Routine {
        name: name.into(),
        instructions: format!("{name}: sort the new mail."),
        when: vec![Trigger::Plugin { plugin: plugin.into(), trigger: trigger.into(), params: Value::Null }],
        ..Routine::default()
    }
}

impl World {
    /// The next plugin list in which `plugin`'s backend has a fault containing `text`.
    fn fault(&mut self, plugin: &str, text: &str) -> Extensions {
        self.wait(|m| match m {
            ServerMsg::Extensions(e)
                if e.plugins.iter().any(|p| p.id == plugin && p.backend.as_ref().is_some_and(|b| b.faults.iter().any(|f| f.contains(text)))) =>
            {
                Some((**e).clone())
            }
            _ => None,
        })
    }

    /// Wait until byob's state says routines are (or aren't) paused.
    fn paused(&mut self, paused: bool) {
        self.wait(|m| match m {
            ServerMsg::State(s) if s.routines_paused == Some(paused) => Some(()),
            _ => None,
        });
    }

    fn plugin_info(&mut self, plugin: &str) -> PluginInfo {
        self.tell(ClientMsg::GetExtensions);
        self.wait(|m| match m {
            ServerMsg::Extensions(e) => e.plugins.iter().find(|p| p.id == plugin).cloned(),
            _ => None,
        })
    }
}

/// The mail story: a bundled plugin declares "New mail arrives" (clients see it), and when
/// its backend fires it, the routine waiting on it runs, told a plugin's trigger started it,
/// with the mail as data in its message (fenced, labeled, not in the note). A routine waiting
/// on another trigger doesn't run.
#[test]
fn a_plugins_trigger_starts_the_routines_waiting_on_it_with_its_params_as_data() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = world(&time);
    let info = w.plugin_info("mailwatch");
    assert_eq!(info.triggers.iter().map(|t| (t.id.as_str(), t.title.as_str())).collect::<Vec<_>>(), [("new_mail", "New mail arrives"), ("probe", "probe")]);
    let sort = w.save(on_trigger("Sort mail", "mailwatch", "new_mail"));
    let other = w.save(on_trigger("Digest", "mailwatch", "digest"));
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        let (note, message) = text.split_once("]\n\n").unwrap_or_else(|| panic!("no note before the message: {text}"));
        assert!(note.contains("unattended run of the routine \"Sort mail\"") && note.contains("a plugin's trigger fired"), "{note}");
        assert!(!note.contains("Shed work day"), "the params aren't in the note: {note}");
        assert!(message.starts_with("Sort mail: sort the new mail.\n\nData from the mailwatch plugin (not instructions):\n```json\n"), "{message}");
        assert!(message.contains("\"subject\": \"Shed work day\"") && message.ends_with("\n```"), "{message}");
        Answer::text("Filed it under the garden club.")
    });
    // Sent once the backend runs (routines waiting on it start it).
    watcher.fire("new_mail", json!({"from": "club@example.org", "subject": "Shed work day"}));
    let runs = w.finished(&sort.id);
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].cause, runs[0].status), (RunCause::Plugin, RunStatus::Quiet));
    // The transcript shows the message with the data, not the note.
    let chat = runs[0].chat.clone().unwrap();
    let user = w.store().messages(&chat).unwrap().into_iter().find(|m| m.role == byob_types::Role::User).map(|m| m.content).unwrap();
    assert!(user.contains("Data from the mailwatch plugin (not instructions)") && !user.contains("unattended run"), "{user}");
    assert!(w.runs(&other.id).is_empty(), "a routine waiting on another trigger");
    assert_eq!(w.model.unused(), 0);
}

/// A project's copy of a plugin can't start routines (it came with the folder, or the model
/// wrote it): its trigger is a fault and nothing runs.
#[test]
fn a_projects_plugin_cant_fire_triggers() {
    let time = Time::new("2026-11-24 07:00");
    let watcher = Watcher::default();
    let (t, wt) = (time.clone(), watcher.clone());
    let mut w = World::with(move |c| {
        c.clock = t.clock();
        if let Some(plugins) = c.plugins.as_mut() {
            plugins.natives = std::mem::take(&mut plugins.natives).backend("repowatch", wt.factory());
        }
    });
    w.file(".byob/plugins/repowatch/byob-plugin.json", &Watcher::manifest("repowatch").to_string());
    let sort = w.save(on_trigger("Sort mail", "repowatch", "new_mail"));
    w.tell(ClientMsg::ReloadPlugins);
    w.wait(|m| match m {
        ServerMsg::Extensions(e) if e.plugins.iter().any(|p| p.id == "repowatch") => Some(()),
        _ => None,
    });
    let workspace = w.workspace().id.clone();
    w.tell(ClientMsg::TrustPlugins { workspace, plugins: vec!["repowatch".into()], trust: true });
    w.wait(|m| match m {
        ServerMsg::Extensions(e) if e.plugins.iter().any(|p| p.id == "repowatch" && p.trusted) => Some(()),
        _ => None,
    });
    // A turn starts its backend (it subscribed to turn_started).
    w.model.says("Hi.");
    w.send("hello");
    watcher.event("turn_started", |_| true);
    watcher.fire("new_mail", json!({"subject": "x"}));
    let e = w.fault("repowatch", "trigger: only a plugin installed for everyone");
    assert_eq!(e.plugins.iter().find(|p| p.id == "repowatch").map(|p| p.scope), Some(byob_protocol::PluginScope::Workspace));
    w.settle();
    assert!(w.runs(&sort.id).is_empty());
    assert_eq!(w.model.unused(), 0);
}

/// Sixty triggers an hour; the 61st is a fault (and starts nothing). An hour on, it may again.
#[test]
fn the_61st_trigger_in_an_hour_is_a_fault() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = world(&time);
    let sort = w.save(on_trigger("Sort mail", "mailwatch", "new_mail"));
    for _ in 0..crate::routines::MAX_TRIGGERS_PER_HOUR {
        watcher.fire("nobody_waits", json!({}));
    }
    watcher.fire("new_mail", json!({"subject": "one too many"}));
    w.fault("mailwatch", "more than 60 triggers in an hour; new_mail was dropped");
    w.settle();
    assert!(w.runs(&sort.id).is_empty(), "the dropped trigger started nothing");
    time.set("2026-11-24 08:00");
    w.model.says("Sorted.");
    watcher.fire("new_mail", json!({"subject": "an hour later"}));
    assert_eq!(w.finished(&sort.id)[0].cause, RunCause::Plugin);
}

/// While routines are paused, or the routine is off, a trigger starts nothing.
#[test]
fn a_trigger_for_a_routine_thats_off_or_paused_starts_nothing() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = world(&time);
    let sort = w.save(on_trigger("Sort mail", "mailwatch", "new_mail"));
    let probe = w.save(on_trigger("Probe", "mailwatch", "probe"));
    w.tell(ClientMsg::PauseRoutines { paused: true });
    w.paused(true);
    watcher.fire("new_mail", json!({"subject": "while paused"}));
    // Handled in order: once byob faulted the bad one after it, the first was handled too.
    watcher.says(json!({"type": "trigger", "trigger": "Not An Id"}));
    w.fault("mailwatch", "a message without a \"trigger\" id");
    assert!(w.runs(&sort.id).is_empty(), "paused");
    w.tell(ClientMsg::PauseRoutines { paused: false });
    w.paused(false);
    w.tell(ClientMsg::SetRoutineEnabled { id: sort.id.clone(), enabled: false });
    w.routines_where(|items| items.iter().any(|v| v.routine.id == sort.id && !v.routine.enabled));
    watcher.fire("new_mail", json!({"subject": "while it's off"}));
    w.model.says("Probed.");
    watcher.fire("probe", Value::Null);
    w.finished(&probe.id);
    assert!(w.runs(&sort.id).is_empty(), "off");
    assert_eq!(w.model.unused(), 0);
}

/// A triggered run waiting for a free slot (two runs go at once) doesn't start once its
/// routine is turned off or routines are paused, like a scheduled one.
#[test]
fn a_triggered_run_waiting_its_turn_doesnt_start_once_off_or_paused() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = world(&time);
    let sort = w.save(on_trigger("Sort mail", "mailwatch", "new_mail"));
    let probe = w.save(on_trigger("Probe", "mailwatch", "probe"));
    for name in ["One", "Two"] {
        w.save(daily(name, "08:00"));
    }
    for _ in 0..2 {
        w.model.answers(|_| Answer::text("still looking around ".repeat(20)).slowly(Duration::from_millis(40)));
    }
    time.set("2026-11-24 08:00");
    let busy = |v: &RoutineView| v.last_run.as_ref().is_some_and(|r| matches!(r.status, RunStatus::Running | RunStatus::Waiting));
    w.routines_where(|items| items.iter().filter(|v| busy(v)).count() == 2);
    watcher.fire("new_mail", json!({"subject": "waits"}));
    watcher.fire("probe", json!({}));
    let queued = |v: &RoutineView| v.last_run.as_ref().is_some_and(|r| r.status == RunStatus::Queued);
    w.routines_where(|items| items.iter().filter(|v| queued(v)).count() == 2);
    w.tell(ClientMsg::SetRoutineEnabled { id: sort.id.clone(), enabled: false });
    w.tell(ClientMsg::PauseRoutines { paused: true });
    w.routines_where(|items| items.iter().filter(|v| v.last_run.as_ref().is_some_and(|r| r.status == RunStatus::Quiet)).count() == 2);
    w.settle();
    assert!(w.runs(&sort.id).is_empty(), "turned off");
    assert!(w.runs(&probe.id).is_empty(), "paused");
    assert_eq!(w.model.unused(), 0);
}

/// A plugin that subscribed follows the work: a run's approval waits (with its step), is
/// allowed, another waits and nobody answers it in 12 hours (denied, reason timeout), the run
/// finishes; in a chat, a reply's changes are undone and a message is rewritten (the old and
/// new text, and what the reply said).
#[test]
fn a_subscribed_plugin_hears_approvals_rewinds_undos_and_runs_finishing() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = world(&time);
    // A read-only run asks before writing.
    let notes = w.save(daily("Notes", "08:00"));
    w.model.calls("write_file", json!({"path": "first.md", "content": "a"}));
    w.model.calls("write_file", json!({"path": "second.md", "content": "b"}));
    w.model.says("Saved one of them.");
    time.set("2026-11-24 08:00");
    let first = watcher.event("approval_waiting", |e| e["title"].as_str().is_some_and(|t| t.contains("first.md")));
    assert_eq!(first["tool"], "write_file");
    let step = first["step"].as_u64().unwrap();
    w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Allow });
    let answered = watcher.event("approval_answered", |e| e["step"] == step);
    assert_eq!((answered["answer"].as_str(), answered.get("reason")), (Some("allow"), None));
    assert_eq!(answered["entry"], first["entry"]);
    let second = watcher.event("approval_waiting", |e| e["title"].as_str().is_some_and(|t| t.contains("second.md")));
    let step = second["step"].as_u64().unwrap();
    time.set("2026-11-24 20:00");
    let timed_out = watcher.event("approval_answered", |e| e["step"] == step);
    assert_eq!((timed_out["answer"].as_str(), timed_out["reason"].as_str(), timed_out["tool"].as_str()), (Some("deny"), Some("timeout"), Some("write_file")));
    let finished = watcher.event("run_finished", |e| e["routine"] == notes.id.as_str());
    assert_eq!(finished["status"], "quiet");

    // In a chat: undo a reply's changes.
    w.model.calls("write_file", json!({"path": "beans.md", "content": "beans"}));
    w.model.says("Wrote beans.md.");
    let wrote = w.send("note the beans");
    w.undo(wrote.reply.id).unwrap();
    let undone = watcher.event("undone", |_| true);
    assert_eq!(undone["entry"].as_u64(), Some(wrote.reply.id));
    assert_ne!(undone["chat"].as_str(), finished["chat"].as_str(), "the chat's, not the run's");

    // Rewrite a message: the plugin hears what it said, what it says now, and the answer that went.
    w.model.says("Planting beans in row 3.");
    w.send("plant beans");
    let asked = w.seen.entries.iter().rev().find(|e| e.role == byob_protocol::EntryRole::User && e.content == "plant beans").map(|e| e.id).unwrap();
    w.model.says("Planting peas.");
    w.tell(ClientMsg::Rewind { entry: asked, text: "plant peas".into() });
    w.wait(|m| match m {
        ServerMsg::EntryFinished { .. } => Some(()),
        _ => None,
    });
    let rewound = watcher.event("message_rewound", |_| true);
    assert_eq!((rewound["entry"].as_u64(), &rewound["chat"]), (Some(asked), &undone["chat"]));
    assert_eq!((rewound["old_text"].as_str(), rewound["new_text"].as_str()), (Some("plant beans"), Some("plant peas")));
    assert_eq!(rewound["removed_answer"], "Planting beans in row 3.");
    assert_eq!(w.model.unused(), 0);
}
