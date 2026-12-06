//! Companions, regressions found in review: a question answered in a wake lets go of it like an
//! approval; a check-in time saved with a companion moves (or removes) its Check-in watch; your
//! new chat never starts in a companion's computer; a wake's card says "Always" is for the
//! companion; wakes waiting for you leave their slot to others; a wake nobody answered in 12
//! hours is denied and plugins hear why; pausing stops a running wake; deleting a companion
//! can take everything of it.

use byob_plugins::Embedded;
use byob_plugins::native::{NativeBackend, NativeFactory, Outbox};
use byob_protocol::ApprovalAnswer;
use byob_protocol::companions::{CHECK_IN_FIELD, Companion, CompanionEventKind, CompanionStatus, CompanionView};
use byob_types::routine::Trigger;

use super::routines::Time;
use super::*;
use crate::companions::schedule::check_in_id;

fn named(name: &str) -> Companion {
    Companion { name: name.into(), about: format!("You are {name}."), quiet: None, ..Companion::default() }
}

/// Hears every engine event it's sent.
#[derive(Clone, Default)]
struct Spy(Arc<Mutex<Vec<Value>>>);

impl NativeBackend for Spy {
    fn event(&mut self, event: &Value, _out: &Outbox) {
        self.0.lock().unwrap().push(event.clone());
    }
    fn request(&mut self, method: &str, _params: &Value, _out: &Outbox) -> Result<Value, String> {
        Err(format!("the spy has no {method}"))
    }
}

/// byob on `time` with a plugin that hears approval events.
fn spied(time: &Time, spy: &Spy) -> World {
    let (t, s) = (time.clone(), spy.clone());
    World::with(move |c| {
        c.clock = t.clock();
        let manifest = json!({"id": "spy", "name": "Spy", "backend": {"native": "spy", "events": ["approval_waiting", "approval_answered"]}});
        let factory: NativeFactory = {
            let s = s.clone();
            Arc::new(move || Box::new(s.clone()) as Box<dyn NativeBackend>)
        };
        if let Some(p) = c.plugins.as_mut() {
            p.bundled.push(Embedded { id: "spy".into(), files: [("byob-plugin.json".to_owned(), manifest.to_string())].into_iter().collect() });
            p.natives = std::mem::take(&mut p.natives).backend("spy", factory);
        }
    })
}

/// The time of companion `id`'s Check-in watch, if it has one.
fn check_in_at(w: &World, id: &str) -> Option<String> {
    let rid = check_in_id(id);
    w.engine.probe(move |e| {
        e.routines.list.get(&rid).and_then(|r| {
            r.when.iter().find_map(|t| match t {
                Trigger::Schedule { at, .. } => Some(at.clone()),
                _ => None,
            })
        })
    })
}

fn with_check_in(mut c: Companion, v: Value) -> Companion {
    c.extra.insert(CHECK_IN_FIELD.into(), v);
    c
}

/// Regression: a check-in time given with a companion (the New flow, or `create_companion` /
/// `update_companion` in a chat, `null` for none) was ignored: it always checked in at 08:00.
/// Now the engine moves its Check-in watch there, or deletes it, and doesn't keep the field.
#[test]
fn a_check_in_time_saved_with_a_companion_moves_or_removes_its_check_in() {
    let mut w = World::new();
    let v = w.save_companion(with_check_in(named("Wren"), json!("07:30")));
    assert_eq!(check_in_at(&w, "wren").as_deref(), Some("07:30"));
    assert!(v.companion.extra.get(CHECK_IN_FIELD).is_none(), "its routine is where it lives");
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(w.home.path().join("companions.json")).unwrap()).unwrap();
    assert!(saved["companions"][0].get(CHECK_IN_FIELD).is_none(), "{saved}");
    let c = v.companion;
    w.tell(ClientMsg::SaveCompanion { companion: with_check_in(c.clone(), json!("18:15")) });
    assert_eq!(check_in_at(&w, "wren").as_deref(), Some("18:15"), "moved");
    w.tell(ClientMsg::SaveCompanion { companion: with_check_in(c.clone(), Value::Null) });
    assert_eq!(check_in_at(&w, "wren"), None, "off");
    w.tell(ClientMsg::SaveCompanion { companion: c.clone() });
    assert_eq!(check_in_at(&w, "wren"), None, "a save without it leaves it off");
    w.tell(ClientMsg::SaveCompanion { companion: with_check_in(c, json!("09:00")) });
    assert_eq!(check_in_at(&w, "wren").as_deref(), Some("09:00"), "made again");
    // A new one with none asked for checks in at 08:00; one made with null has none.
    w.save_companion(named("Robin"));
    assert_eq!(check_in_at(&w, "robin").as_deref(), Some(crate::companions::schedule::CHECK_IN_AT));
    w.save_companion(with_check_in(named("Finch"), Value::Null));
    assert_eq!(check_in_at(&w, "finch"), None);
}

/// Regression: New chat while a companion's chat was in view started your chat in its
/// computer. Now a new chat never starts there, asked for or not.
#[test]
fn a_new_chat_never_starts_in_a_companions_computer() {
    let mut w = World::new();
    let v = w.save_companion(named("Wren"));
    let (home, computer) = (v.companion.home.unwrap(), v.companion.project.unwrap());
    w.open_chat(&home);
    for asked in [None, Some(computer.clone())] {
        w.tell(ClientMsg::NewChat { workspace: asked.clone() });
        let ws = w.wait(|m| match m {
            ServerMsg::ChatOpened { chat: None, workspace } => Some(workspace.clone()),
            _ => None,
        });
        assert_ne!(ws.as_deref(), Some(computer.as_str()), "asked for {asked:?}");
    }
}

/// Regression: a question card (ask_user) answered in a wake left it "waiting for you": its
/// time didn't count and its slot stayed taken. Now an answer lets go of it like an approval
/// does, and plugins hear it was answered.
#[test]
fn answering_a_question_in_a_wake_lets_go_of_it() {
    let time = Time::new("2026-11-24 07:00");
    let spy = Spy::default();
    let mut w = spied(&time, &spy);
    w.save_companion(named("Wren"));
    w.model.calls("ask_user", json!({"question": "Which bed?", "options": ["North", "South"]}));
    w.model.answers(|r| {
        assert!(r.last_result().contains("North"), "{}", r.last_result());
        Answer::text("North it is. ".repeat(20)).slowly(Duration::from_millis(20))
    });
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (_, _, _, _, _, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    w.companions_where(|items| items[0].state.waiting == 1);
    w.tell(ClientMsg::AnswerQuestion { step: step.unwrap(), text: "North".into() });
    w.companions_where(|items| items[0].state.waiting == 0 && items[0].state.status == CompanionStatus::Working);
    w.companions_where(|items| items[0].state.status == CompanionStatus::Idle);
    let seen = spy.0.lock().unwrap().clone();
    let answered = seen.iter().find(|v| v["event"] == "approval_answered").unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(answered["answer"], crate::plugin_events::ANSWER_REPLIED);
    assert_eq!(w.model.unused(), 0);
}

/// Regression: a wake's card offered "Always allow X (in this chat)" and "…in every chat",
/// but "Always" there is the companion's alone. The card now says so.
#[test]
fn a_wakes_card_says_always_is_for_the_companion() {
    let mut w = World::new();
    w.save_companion(named("Wren"));
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.says("Left it.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (_, _, _, _, _, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    let step = step.unwrap();
    let always_for = w.engine.probe(move |e| e.pending.get(&step).and_then(|p| p.step.always_for.clone()));
    assert_eq!(always_for.as_deref(), Some("Wren"));
    w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Deny });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Idle && items[0].state.wakes_today == 1);
    assert_eq!(w.model.unused(), 0);
}

/// Regression: two wakes waiting for an approval (up to 12 hours) held both slots, so no
/// other companion could work. Now only wakes that work take a slot.
#[test]
fn wakes_waiting_for_you_leave_their_slot() {
    let mut w = World::new();
    for name in ["Wren", "Robin", "Finch"] {
        w.save_companion(named(name));
    }
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.calls("write_file", json!({"path": "b.md", "content": "b"}));
    w.model.says("Nothing new.");
    w.model.says("Left it.");
    w.model.says("Left it.");
    let mut steps = Vec::new();
    for id in ["wren", "robin"] {
        w.tell(ClientMsg::WakeCompanion { id: id.into(), text: String::new() });
        let (_, _, _, _, _, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
        steps.push(step.unwrap());
    }
    w.tell(ClientMsg::WakeCompanion { id: "finch".into(), text: String::new() });
    w.activity_has("finch", "quiet");
    for step in steps {
        w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Deny });
    }
    w.companions_where(|items| items.iter().all(|v| v.state.status == CompanionStatus::Idle && v.state.wakes_today == 1));
    assert_eq!(w.model.unused(), 0);
}

/// A wake's card nobody answered in 12 hours is denied with [`NOBODY_ANSWERED`] (the model
/// reads why); plugins hear `approval_answered` with reason `timeout`; it's no longer waiting,
/// and its activity has how it ended.
///
/// [`NOBODY_ANSWERED`]: crate::companions::wake::NOBODY_ANSWERED
#[test]
fn a_wake_nobody_answers_is_denied_after_12_hours() {
    let time = Time::new("2026-11-24 07:00");
    let spy = Spy::default();
    let mut w = spied(&time, &spy);
    w.save_companion(named("Wren"));
    // Its 8:00 check-in would wake it in between.
    w.tell(ClientMsg::SetRoutineEnabled { id: check_in_id("wren"), enabled: false });
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.answers(|r| {
        assert!(r.last_result().contains(crate::companions::wake::NOBODY_ANSWERED), "{}", r.last_result());
        Answer::text("I'll leave it.")
    });
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    w.companions_where(|items| items[0].state.waiting == 1);
    time.set("2026-11-24 19:01");
    w.companions_where(|items| items[0].state.waiting == 0 && items[0].state.status == CompanionStatus::Idle);
    w.model.check();
    let items = w.activity_has("wren", "quiet");
    assert_eq!(items[0].title, "Wren: nothing new");
    let seen = spy.0.lock().unwrap().clone();
    let answered = seen.iter().find(|v| v["event"] == "approval_answered").unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!((answered["answer"].as_str(), answered["reason"].as_str()), (Some("deny"), Some(crate::plugin_events::REASON_TIMEOUT)));
    assert_eq!(answered["actor"], "wren");
    assert_eq!(w.model.unused(), 0);
}

/// Regression: pausing a companion only dropped its queued wakes; one already working went on.
#[test]
fn pausing_a_companion_stops_its_running_wake() {
    let mut w = World::new();
    w.save_companion(named("Wren"));
    w.model.answers(|_| Answer::text("reading the mail ".repeat(500)).slowly(Duration::from_millis(20)));
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Working);
    w.tell(ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Asleep);
    w.settle();
    assert!(!w.engine.probe(|e| e.companions.wakes.running("wren")), "its wake stopped");
}

/// Deleting a companion with "also delete its notes, history and files": its notes, activity,
/// feedback, computer (project and folder) and every chat go, and its home chat isn't made
/// again.
#[test]
fn deleting_a_companion_can_take_everything_of_it() {
    let mut w = World::new();
    let v: CompanionView = w.save_companion(named("Wren"));
    let (home, project) = (v.companion.home.clone().unwrap(), v.companion.project.clone().unwrap());
    w.model.says("Nothing new.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.activity_has("wren", "quiet");
    let data = w.home.path().join("companions").join("wren");
    std::fs::write(data.join("files").join("notes.md"), "mine").unwrap();
    std::fs::write(data.join("memory.md"), "# Memory\n\n- Read the club mail first\n").unwrap();
    assert!(data.join("activity.jsonl").exists());
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: true, forget: true });
    w.companions_where(<[CompanionView]>::is_empty);
    assert!(!data.exists(), "nothing of it stays");
    assert!(w.store().chat(&home).unwrap().is_none(), "its home chat went");
    let listed = w.store().list_chats(100, None).unwrap().chats;
    assert!(listed.iter().all(|c| c.origin.is_none()), "{listed:?}");
    assert!(w.engine.probe(move |e| e.workspaces.get(&project).is_none()), "its computer went");
}

/// Regression: deleting everything of a companion while it worked (an always-working one
/// nearly always is) left the chat it worked in, an empty project and its folder behind. Now
/// what's left goes once its run has stopped: nothing of it stays, as when it was idle.
#[test]
fn deleting_everything_while_it_works_takes_all_of_it_once_its_run_stops() {
    let mut w = World::new();
    let v: CompanionView = w.save_companion(named("Wren"));
    let project = v.companion.project.clone().unwrap();
    w.model.answers(|_| Answer::text("reading the mail ".repeat(500)).slowly(Duration::from_millis(20)));
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Working);
    let data = w.home.path().join("companions").join("wren");
    std::fs::write(data.join("files").join("notes.md"), "mine").unwrap();
    std::fs::write(data.join("memory.md"), "# Memory\n").unwrap();
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: false, forget: true });
    w.companions_where(<[CompanionView]>::is_empty);
    let deadline = Instant::now() + PATIENCE;
    while w.engine.probe(|e| !e.turns.is_empty() || !e.companions.leaving.is_empty()) {
        assert!(Instant::now() < deadline, "its deletion never finished");
        std::thread::sleep(Duration::from_millis(20));
    }
    w.settle();
    assert!(!data.exists(), "nothing of it stays: {:?}", std::fs::read_dir(&data).map(|d| d.flatten().map(|e| e.path()).collect::<Vec<_>>()));
    assert!(w.engine.probe(move |e| e.workspaces.get(&project).is_none()), "its computer went");
    let listed = w.store().list_chats(100, None).unwrap().chats;
    assert!(listed.is_empty(), "the chat it worked in went too: {listed:?}");
    assert!(!w.home.path().join("companions").join("leaving.json").exists());
}

/// A deletion of everything that byob couldn't finish before it quit (its run was still
/// stopping) is finished when byob starts again.
#[test]
fn a_deletion_left_unfinished_is_finished_after_a_restart() {
    let mut w = World::new();
    let v: CompanionView = w.save_companion(named("Wren"));
    let (home, project) = (v.companion.home.clone().unwrap(), v.companion.project.clone().unwrap());
    let data = w.home.path().join("companions").join("wren");
    assert!(data.join("files").exists());
    // As byob left it: the companion gone from the list, the rest of it noted to go.
    w.engine.probe(|e| {
        e.companions.list.companions.clear();
        e.companions.list.save().unwrap();
    });
    std::fs::write(w.home.path().join("companions").join("leaving.json"), json!([{"id": "wren", "project": project}]).to_string()).unwrap();
    w.restart();
    let deadline = Instant::now() + PATIENCE;
    while data.exists() {
        assert!(Instant::now() < deadline, "what was left of it stayed");
        std::thread::sleep(Duration::from_millis(20));
    }
    w.settle();
    assert!(w.store().chat(&home).unwrap().is_none(), "its home chat went");
    assert!(w.engine.probe(move |e| e.workspaces.get(&project).is_none()), "its computer went");
    assert!(!w.home.path().join("companions").join("leaving.json").exists());
}
