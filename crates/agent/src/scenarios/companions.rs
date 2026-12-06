//! Companions, end to end: saving one makes its computer and home chat; a message in its chat
//! is its turn (its persona, its rules), from the window or the phone; "Check in now" wakes it
//! in a work chat under it, where anything but reading waits for the user and "Always" is for
//! it alone; its time and wake budgets hold, and a third wake waits its turn; a posted update
//! stays and is context; plugins hear which companion; with the plugin off the face goes but
//! the safety stays.

use byob_plugins::Embedded;
use byob_plugins::native::{NativeBackend, NativeFactory, Outbox};
use byob_protocol::companions::{ActivityItem, Companion, CompanionEventKind, CompanionStatus, CompanionView, Goal};
use byob_protocol::{ApprovalAnswer, ConfigScope};
use byob_types::config::{Approvals, EnvKind};

use super::channels::ME;
use super::routines::Time;
use super::*;
use crate::companions::Update;

/// A machine with Docker (so a companion's computer is a container).
struct Docker;

impl byob_tools::EnvControl for Docker {
    fn describe(&self, ws: &Path, _plan: &byob_tools::EnvPlan) -> byob_protocol::WorkspaceEnv {
        byob_protocol::WorkspaceEnv { workspace: ws.display().to_string(), ..Default::default() }
    }
    fn apply(&self, _ws: &Path, _action: &byob_protocol::EnvAction) -> Result<String, String> {
        Ok(String::new())
    }
    fn support(&self) -> byob_protocol::EnvSupport {
        byob_protocol::EnvSupport { runtime: Some("docker".into()), ..Default::default() }
    }
    fn check_containers(&self) -> Result<String, String> {
        Ok("Docker answers".into())
    }
    fn forget(&self, _ws: &Path) -> Result<String, String> {
        Ok(String::new())
    }
}

fn wren() -> Companion {
    Companion {
        name: "Wren".into(),
        about: "You keep an eye on the garden club mail and my reading list.".into(),
        goals: vec![Goal { text: "Watch the garden club mail".into(), ..Goal::default() }],
        // Its status would say Quiet at night in the zone the tests run in.
        quiet: None,
        ..Companion::default()
    }
}

fn named(name: &str) -> Companion {
    Companion { name: name.into(), about: format!("You are {name}."), quiet: None, ..Companion::default() }
}

/// An event: (companion, chat, kind, title, body, step).
pub(super) type Event = (String, Option<String>, CompanionEventKind, String, String, Option<u64>);

impl World {
    /// The next companion list byob sends that `f` accepts.
    pub(super) fn companions_where(&mut self, mut f: impl FnMut(&[CompanionView]) -> bool) -> Vec<CompanionView> {
        self.wait(|m| match m {
            ServerMsg::Companions { items, .. } if f(items) => Some(items.clone()),
            _ => None,
        })
    }

    /// The companions as byob sees them now.
    pub(super) fn companions_now(&self) -> Vec<CompanionView> {
        match self.engine.probe(|e| e.companions_msg()) {
            ServerMsg::Companions { items, .. } => items,
            _ => Vec::new(),
        }
    }

    /// Save a companion as a client would; its saved view.
    pub(super) fn save_companion(&mut self, c: Companion) -> CompanionView {
        let name = c.name.clone();
        self.tell(ClientMsg::SaveCompanion { companion: c });
        let items = self.companions_where(|items| items.iter().any(|v| v.companion.name == name && v.companion.home.is_some()));
        items.into_iter().find(|v| v.companion.name == name).unwrap()
    }

    /// The next companion event `f` accepts.
    pub(super) fn companion_event(&mut self, mut f: impl FnMut(&Event) -> bool) -> Event {
        self.wait(|m| match m {
            ServerMsg::CompanionEvent { companion, chat, kind, title, body, step, .. } => {
                let e = (companion.clone(), chat.clone(), *kind, title.clone(), body.clone(), *step);
                f(&e).then_some(e)
            }
            _ => None,
        })
    }

    /// Companion `id`'s activity, newest first.
    pub(super) fn activity(&mut self, id: &str) -> Vec<ActivityItem> {
        self.tell(ClientMsg::ListCompanionActivity { id: id.into(), before: None });
        self.wait(|m| match m {
            ServerMsg::CompanionActivity { companion, items } if companion == id => Some(items.clone()),
            _ => None,
        })
    }

    /// Wait until companion `id`'s activity has an item of `kind`.
    pub(super) fn activity_has(&mut self, id: &str, kind: &str) -> Vec<ActivityItem> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let items = self.activity(id);
            if items.iter().any(|i| i.kind == kind) {
                return items;
            }
            assert!(Instant::now() < deadline, "no {kind} in {id}'s activity: {items:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// Saving a new companion makes its computer (a project of its own at
/// `<data>/companions/<id>/files`, filed under it, in a container when the machine has one)
/// and its home chat (filed under it), and every client hears.
#[test]
fn saving_a_companion_makes_its_computer_and_home_chat() {
    let mut w = World::with(|c| c.envs = Some(Arc::new(Docker)));
    let v = w.save_companion(Companion { model: None, ..wren() });
    let c = &v.companion;
    assert_eq!((c.id.as_str(), c.unattended, v.state.status), ("wren", Approvals::ReadOnly, CompanionStatus::Idle));
    assert_eq!(c.goals[0].id, "g1");
    let project = c.project.clone().expect("its computer");
    let home = c.home.clone().expect("its home chat");
    let ws = w.wait(|m| match m {
        ServerMsg::Workspaces { items, .. } => items.iter().find(|x| x.id == project && x.companion.is_some()).cloned(),
        _ => None,
    });
    assert_eq!((ws.companion.as_deref(), ws.env, ws.name.as_str()), (Some("wren"), EnvKind::Container, "Wren"));
    let files = w.home.path().join("companions").join("wren").join("files").canonicalize().unwrap();
    assert_eq!(ws.folder, files.display().to_string());
    let row = w.store().chat(&home).unwrap().unwrap();
    assert_eq!((row.origin.as_deref(), row.title.as_str(), row.workspace.as_path()), (Some("companion:wren"), "Wren", files.as_path()));
    let saved: Value = serde_json::from_str(&std::fs::read_to_string(w.home.path().join("companions.json")).unwrap()).unwrap();
    assert_eq!((saved["companions"][0]["id"].as_str(), saved["companions"][0]["home"].as_str()), (Some("wren"), Some(home.as_str())));
    // Names are unique.
    w.tell(ClientMsg::SaveCompanion { companion: Companion { name: "WREN".into(), ..wren() } });
    let refused = w.wait(|m| match m {
        ServerMsg::Notice { level: NoticeLevel::Error, text } => Some(text.clone()),
        _ => None,
    });
    assert!(refused.contains("already a companion called \"Wren\""), "{refused}");
    // Without a container runtime it runs on this machine.
    let mut plain = World::new();
    let v = plain.save_companion(wren());
    let p = v.companion.project.clone().unwrap();
    let ws = plain.wait(|m| match m {
        ServerMsg::Workspaces { items, .. } => items.iter().find(|x| x.id == p).cloned(),
        _ => None,
    });
    assert_eq!(ws.env, EnvKind::Auto);
    assert_eq!(plain.activity("wren")[0].kind, "created");
}

/// A message in its home chat is its turn: its persona is in the system prompt, it has
/// update_goal, its answer carries it, and it runs under the attended rules (here the chat's,
/// which let a write run). A message from the phone in the same chat keeps all of that.
#[test]
fn a_message_in_its_chat_is_its_attended_turn_from_the_window_or_the_phone() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, phone) = super::channels::world(&time);
    w.pair(&phone);
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.open_chat(&home);
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        assert!(r.system().contains("About you:\nYou keep an eye on the garden club mail"), "{}", r.system());
        assert!(r.system().contains("- [g1] Watch the garden club mail (active)"), "{}", r.system());
        let at = |s: &str| r.system().find(s).unwrap();
        assert!(at("## You are Wren") > at("Running code:"), "after the plugins' parts");
        assert!(r.tools().contains(&"update_goal".to_owned()), "{:?}", r.tools());
        Answer::call("write_file", json!({"path": "notes.md", "content": "shed"}))
    });
    w.model.answers(|r| {
        assert!(r.last_result().contains("notes.md"), "{}", r.last_result());
        Answer::call("update_goal", json!({"goal": "g1", "progress": "Read this week's mail."}))
    });
    w.model.says("Noted the shed.");
    let turn = w.send("Write down that the shed is in May.");
    turn.step("write_file").done();
    turn.step("update_goal").done();
    assert_eq!(turn.reply.actor.as_deref(), Some("wren"));
    let items = w.companions_where(|items| items.iter().any(|v| v.companion.goals[0].progress == "Read this week's mail."));
    assert_eq!(items[0].companion.goals[0].progress, "Read this week's mail.");

    // From the phone: /find its chat, then reply. Same persona, same companion.
    let mut seen = phone.count();
    phone.text(ME, "/find Wren", None);
    let found = phone.next(&mut seen);
    let buttons = found["buttons"].as_array().unwrap_or_else(|| panic!("{found}"));
    phone.says(json!({"type": "inbound", "channel": "chat", "peer": ME, "button": buttons[0]["id"]}));
    let resumed = phone.next(&mut seen);
    assert_eq!(resumed["chat"], home.as_str());
    assert!(resumed.get("routine").is_none(), "its chat isn't a routine's run: {resumed}");
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        assert!(r.user_texts().last().unwrap().contains("sent this from their phone"));
        Answer::text("In May.")
    });
    phone.text(ME, "when is the shed?", Some(&format!("m{seen}")));
    let answer = phone.next(&mut seen);
    assert_eq!(answer["body"], "In May.");
    w.settle();
    let entries = w.store().messages(&home).unwrap();
    assert_eq!(entries.last().unwrap().actor.as_deref(), Some("wren"), "the phone's turn is Wren's too");
    w.model.check();
}

/// "Check in now": a work chat under it; a write waits (the client hears which step); "Always"
/// gives that tool to it alone (no stored grant); a must-confirm call asks even so.
#[test]
fn a_wake_works_alone_asks_before_writing_and_always_is_for_it_alone() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("You are Wren, working on your own") && text.contains("nobody is watching"), "{text}");
        assert!(text.contains("pressed Check in now"), "{text}");
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        for t in ["report", "text_me", "update_goal"] {
            assert!(r.tools().contains(&t.to_owned()), "{t}: {:?}", r.tools());
        }
        Answer::call("write_file", json!({"path": "club.md", "content": "work day Sat"}))
    });
    w.model.answers(|_| Answer::call("report", json!({"title": "Club work day Sat 9:00", "body": "Wrote it down."})));
    w.model.says("Reported.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (who, chat, _, title, body, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    let chat = chat.unwrap();
    assert_eq!((who.as_str(), title.as_str()), ("wren", "Wren is waiting for you"));
    assert!(body.contains("club.md"), "{body}");
    assert_ne!(chat, home, "a work chat, not its home chat");
    let row = w.store().chat(&chat).unwrap().unwrap();
    assert_eq!(row.origin.as_deref(), Some("companion:wren"));
    assert!(row.title.starts_with("Wren · Check-in · "), "{}", row.title);
    let items = w.companions_where(|items| items[0].state.status == CompanionStatus::Waiting);
    assert_eq!((items[0].state.waiting, items[0].state.chat.as_deref()), (1, Some(chat.as_str())));
    // Answered from the notification: the step it named.
    w.tell(ClientMsg::Approve { step: step.expect("the step to answer"), answer: ApprovalAnswer::Always });
    let (_, _, _, title, _, _) = w.companion_event(|e| e.2 == CompanionEventKind::Reported);
    assert_eq!(title, "Club work day Sat 9:00");
    let items = w.companions_where(|items| items[0].companion.grants == ["write_file"] && items[0].state.status == CompanionStatus::Idle);
    assert_eq!(items[0].state.wakes_today, 1);
    let store = w.store();
    assert!(!store.is_allowed(&chat, "write_file").unwrap() && !store.is_allowed(&home, "write_file").unwrap(), "no stored grant");
    assert!(w.store().chat(&chat).unwrap().unwrap().workspace.join("club.md").exists());
    w.activity_has("wren", "reported");

    // Next time it writes without asking; a must-confirm call (making a routine) still asks,
    // granted or not.
    w.tell(ClientMsg::SaveCompanion { companion: Companion { grants: vec!["write_file".into(), "create_routine".into()], ..items[0].companion.clone() } });
    w.companions_where(|items| items[0].companion.grants.len() == 2);
    w.model.calls("write_file", json!({"path": "again.md", "content": "x"}));
    w.model.answers(|r| {
        assert!(r.last_result().contains("again.md"), "ran without asking: {}", r.last_result());
        Answer::call("create_routine", json!({"name": "Mail", "instructions": "Read the club mail."}))
    });
    w.model.says("Couldn't.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: "Note it again.".into() });
    let (_, chat2, _, _, body, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    assert!(body.contains("Mail"), "{body}");
    assert!(w.store().chat(&chat2.unwrap()).unwrap().unwrap().title.starts_with("Wren · Asked · "));
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Deny });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Idle && items[0].state.wakes_today == 2);
    assert_eq!(w.model.unused(), 0);
}

/// A wake past its `run_minutes` (approval waits left out) is stopped and ends "ran too long";
/// past `wakes_per_day` a wake is skipped and noted.
#[test]
fn wakes_keep_to_their_time_and_day_budgets() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let mut c = wren();
    c.budget.run_minutes = 5;
    c.budget.wakes_per_day = 2;
    w.save_companion(c);
    // Its 8:00 check-in would be one of the wakes counted here.
    w.tell(ClientMsg::SetRoutineEnabled { id: crate::companions::schedule::check_in_id("wren"), enabled: false });
    // Waits two hours for an approval (doesn't count), then works on slowly.
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.answers(|_| Answer::text("still reading the mail ".repeat(400)).slowly(Duration::from_millis(20)));
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (_, chat, _, _, _, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    time.set("2026-11-24 09:00");
    w.settle();
    assert_eq!(w.companions_now()[0].state.status, CompanionStatus::Waiting, "two hours waiting isn't working");
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Allow });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Working);
    time.set("2026-11-24 09:04");
    w.settle();
    assert_eq!(w.companions_now()[0].state.status, CompanionStatus::Working, "4 minutes of work is fine");
    time.set("2026-11-24 09:06");
    let (_, _, _, title, body, _) = w.companion_event(|e| e.2 == CompanionEventKind::Failed);
    assert_eq!((title.as_str(), body.as_str()), ("Wren ran too long", crate::companions::wake::RAN_TOO_LONG));
    let chat = chat.unwrap();
    w.open_chat(&chat);
    assert_eq!(w.seen.entries.last().unwrap().error.as_deref(), Some(crate::companions::wake::RAN_TOO_LONG));

    // The second wake of the day runs; the third is skipped.
    w.model.says("Nothing new.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.activity_has("wren", "quiet");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let refused = w.wait(|m| match m {
        ServerMsg::Notice { level: NoticeLevel::Error, text } => Some(text.clone()),
        _ => None,
    });
    assert!(refused.contains("already woke 2 times"), "{refused}");
    let items = w.activity_has("wren", "skipped");
    assert_eq!(items[0].status.as_deref(), Some("skipped"));
    // A day later it may wake again.
    time.set("2026-11-25 09:10");
    w.model.says("Nothing new.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.companions_where(|items| items[0].state.wakes_today == 1 && items[0].state.status == CompanionStatus::Idle);
    assert_eq!(w.model.unused(), 0);
}

/// Three companions woken at once: two work, the third waits its turn, then all three are done.
#[test]
fn a_third_wake_waits_for_a_free_slot() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    for name in ["Wren", "Robin", "Finch"] {
        w.save_companion(named(name));
    }
    for _ in 0..3 {
        w.model.answers(|_| Answer::text("looking around ".repeat(10)).slowly(Duration::from_millis(30)));
    }
    for id in ["wren", "robin", "finch"] {
        w.tell(ClientMsg::WakeCompanion { id: id.into(), text: String::new() });
    }
    let mut most = 0;
    let mut idle_while_others_work = false;
    w.companions_where(|items| {
        let working = items.iter().filter(|v| v.state.status == CompanionStatus::Working).count();
        most = most.max(working);
        idle_while_others_work |= working == 2 && items.iter().any(|v| v.state.status == CompanionStatus::Idle && v.state.last_active.is_none());
        items.iter().all(|v| v.state.wakes_today == 1 && v.state.status == CompanionStatus::Idle)
    });
    assert_eq!(most, 2);
    assert!(idle_while_others_work, "the third waited");
    assert_eq!(w.model.unused(), 0);
}

/// A posted update is a message from the companion in its chat: saved (after a restart too)
/// and part of the next turn's context.
#[test]
fn a_posted_update_stays_and_is_context() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.open_chat(&home);
    let posted = {
        let home = home.clone();
        w.engine.probe(move |e| {
            let update = Update {
                actor: Some("wren".into()),
                kind: "digest".into(),
                title: "Club work day Sat 9:00".into(),
                body: "RSVP sent. 2 books on your list are on sale.".into(),
                link: Some("c-work".into()),
            };
            e.post_update(&home, update)
        })
    };
    let id = posted.unwrap();
    let shown = w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.id == id => Some(e.clone()),
        _ => None,
    });
    assert_eq!(shown.actor.as_deref(), Some("wren"));
    assert_eq!(byob_protocol::companions::update_link(&shown.content), Some("c-work"));
    w.restart();
    w.open_chat(&home);
    let e = w.seen.entries.iter().find(|e| e.id == id).expect("saved");
    assert!(e.content.starts_with("**Club work day Sat 9:00**") && e.actor.as_deref() == Some("wren"), "{e:?}");
    w.model.answers(|r| {
        assert!(r.assistant_texts().iter().any(|t| t.contains("RSVP sent.")), "{:?}", r.assistant_texts());
        Answer::text("Yes, Saturday.")
    });
    assert_eq!(w.send("Is the work day Saturday?").error, None);
    // Nor does a chat that isn't there.
    let refused = w.engine.probe(|e| e.post_update("no-such-chat", Update::default()));
    assert!(refused.is_err());
    w.model.check();
}

/// What a companion posts for you is kept apart from its activity: clients hear it at once
/// (with the message's id, for thumbs on its page), and a busy day of its own work (more
/// activity than the log keeps) or a restart doesn't push it out. A hand-off's result for a
/// room isn't something it found for you.
#[test]
fn what_it_found_outlives_a_busy_day() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    let post = |kind: &str, title: &str| {
        let (home, kind, title) = (home.clone(), kind.to_owned(), title.to_owned());
        move |e: &mut crate::Engine| {
            let update = Update { actor: Some("wren".into()), kind, title, body: "Both fit the slab.".into(), link: Some("c-work".into()) };
            e.post_update(&home, update)
        }
    };
    let id = w.engine.probe(post("finding", "Two shed kits under budget")).unwrap();
    let items = w.wait(|m| match m {
        ServerMsg::CompanionFound { companion, items } if companion == "wren" => Some(items.clone()),
        _ => None,
    });
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!((items[0].kind.as_str(), items[0].entry, items[0].chat.as_deref()), ("finding", Some(id), Some(home.as_str())));
    assert_eq!(items[0].body, "Both fit the slab.");
    w.engine.probe(post("handoff", "Robin's answer")).unwrap();
    // A busy day: more activity than its log keeps.
    w.engine.probe(|e| {
        for i in 0..(crate::companions::ACTIVITY_LINES + 100) {
            let at = e.now_ms();
            e.activity("wren", ActivityItem { at, kind: "worked".into(), title: format!("Worked on: item {i}"), ..ActivityItem::default() });
        }
    });
    w.restart();
    w.tell(ClientMsg::ListCompanionFound { id: "wren".into() });
    let items = w.wait(|m| match m {
        ServerMsg::CompanionFound { companion, items } if companion == "wren" => Some(items.clone()),
        _ => None,
    });
    assert_eq!(items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(), ["Two shed kits under budget"], "kept, and no hand-off");
    assert_eq!(items[0].entry, Some(id));
    assert!(!w.activity("wren").iter().any(|i| i.title == "Two shed kits under budget"), "its activity rolled past it");
}

/// What it found follows its chat: a question you answered there is answered (it leaves
/// "Needs you"), a thumb you gave there shows, and deleting the chat takes what it posted
/// there with it (not brought back from its activity, where the post is a title only).
#[test]
fn what_it_found_follows_its_chat() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    let post = |kind: &str, title: &str| {
        let (home, kind, title) = (home.clone(), kind.to_owned(), title.to_owned());
        move |e: &mut crate::Engine| {
            let update = Update { actor: Some("wren".into()), kind, title, body: "Two work days.".into(), link: None };
            e.post_update(&home, update)
        }
    };
    let found = |w: &mut World, ok: &dyn Fn(&[ActivityItem]) -> bool| {
        w.wait(|m| match m {
            ServerMsg::CompanionFound { companion, items } if companion == "wren" && ok(items) => Some(items.clone()),
            _ => None,
        })
    };
    w.engine.probe(post("question", "Which Saturday suits you?")).unwrap();
    found(&mut w, &|i| i.len() == 1);
    let finding = w.engine.probe(post("finding", "Two shed kits under budget")).unwrap();
    let items = found(&mut w, &|i| i.len() == 2);
    assert_eq!(items[1].status, None, "not answered yet");
    w.tell(ClientMsg::Feedback { chat: home.clone(), entry: finding, signal: "up".into(), text: String::new() });
    w.open_chat(&home);
    w.model.says("Noted.");
    w.send("The first one.");
    w.tell(ClientMsg::ListCompanionFound { id: "wren".into() });
    let items = found(&mut w, &|i| i.len() == 2 && i[1].status.is_some());
    assert_eq!((items[1].title.as_str(), items[1].status.as_deref()), ("Which Saturday suits you?", Some("answered")));
    assert_eq!((items[0].entry, items[0].feedback.as_deref()), (Some(finding), Some("up")), "the thumb given in the chat");
    w.tell(ClientMsg::DeleteChat { id: home.clone() });
    found(&mut w, &|i| i.is_empty());
    w.tell(ClientMsg::ListCompanionFound { id: "wren".into() });
    assert!(found(&mut w, &|_| true).is_empty(), "not brought back from its activity");
    let text = std::fs::read_to_string(w.home.path().join("companions").join("wren").join("found.jsonl")).unwrap();
    assert!(!text.contains("Two work days."), "its words went with the chat: {text}");
    assert!(w.activity("wren").iter().all(|i| i.body.is_empty() || !i.kind.starts_with("posted_")), "a post is a title in its activity");
}

/// Plugins hear which companion: engine events and tool requests in its chat carry `actor`;
/// elsewhere they don't.
#[test]
fn backend_events_and_tool_requests_carry_the_actor() {
    #[derive(Clone, Default)]
    struct Spy(Arc<Mutex<Vec<Value>>>);
    impl NativeBackend for Spy {
        fn event(&mut self, event: &Value, _out: &Outbox) {
            self.0.lock().unwrap().push(event.clone());
        }
        fn request(&mut self, method: &str, params: &Value, _out: &Outbox) -> Result<Value, String> {
            self.0.lock().unwrap().push(json!({"request": method, "params": params}));
            Ok(json!("peeked"))
        }
    }
    let spy = Spy::default();
    let s = spy.clone();
    let mut w = World::with(move |c| {
        let manifest = json!({
            "id": "spy", "name": "Spy", "backend": {"native": "spy", "events": ["turn_finished"]},
            "tools": [{"name": "peek", "description": "Peek", "run": "backend", "access": "read"}]
        });
        let factory: NativeFactory = {
            let s = s.clone();
            Arc::new(move || Box::new(s.clone()) as Box<dyn NativeBackend>)
        };
        if let Some(p) = c.plugins.as_mut() {
            p.bundled.push(Embedded { id: "spy".into(), files: [("byob-plugin.json".to_owned(), manifest.to_string())].into_iter().collect() });
            p.natives = std::mem::take(&mut p.natives).backend("spy", factory);
        }
    });
    let v = w.save_companion(wren());
    w.open_chat(&v.companion.home.clone().unwrap());
    w.model.calls("peek", json!({}));
    w.model.says("Peeked.");
    w.send("peek please").step("peek").done();
    w.settle();
    let seen = spy.0.lock().unwrap().clone();
    let tool = seen.iter().find(|v| v["request"] == "tool").unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(tool["params"]["actor"], "wren");
    let finished = seen.iter().find(|v| v["event"] == "turn_finished").unwrap_or_else(|| panic!("{seen:?}"));
    assert_eq!(finished["actor"], "wren");
    // An ordinary chat: no actor.
    spy.0.lock().unwrap().clear();
    w.new_chat();
    w.model.calls("peek", json!({}));
    w.model.says("Peeked.");
    w.send("peek here").step("peek").done();
    w.settle();
    let seen = spy.0.lock().unwrap().clone();
    assert!(seen.iter().all(|v| v.get("actor").is_none() && v["params"].get("actor").is_none()), "{seen:?}");
}

/// Off, the companions plugin takes its tools and the persona with it; a wake still runs under
/// the companion's unattended rules.
#[test]
fn with_the_plugin_off_the_face_goes_but_the_safety_stays() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    w.tell(ClientMsg::SetPluginEnabled { scope: ConfigScope::Global, plugin: "companions".into(), enabled: Some(false) });
    w.wait(|m| match m {
        ServerMsg::Extensions(e) => e.plugins.iter().any(|p| p.id == "companions" && !p.enabled).then_some(()),
        _ => None,
    });
    w.open_chat(&v.companion.home.clone().unwrap());
    w.model.answers(|r| {
        assert!(!r.system().contains("## You are Wren"), "{}", r.system());
        for t in ["create_companion", "list_companions", "update_goal"] {
            assert!(!r.tools().contains(&t.to_owned()), "{t}: {:?}", r.tools());
        }
        Answer::text("Hi.")
    });
    let turn = w.send("hello");
    assert_eq!(turn.reply.actor.as_deref(), Some("wren"), "still its chat");
    w.model.calls("write_file", json!({"path": "x.md", "content": "x"}));
    w.model.says("Couldn't.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (_, _, _, _, _, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Deny });
    w.companions_where(|items| items[0].state.status == CompanionStatus::Idle && items[0].state.wakes_today == 1);
    assert_eq!(w.model.unused(), 0);
}

/// A companion always has a home chat: deleting it brings a new, empty one. Asking for the
/// activity of a companion that isn't there gets nothing, and keeps no log for it.
#[test]
fn its_home_chat_comes_back_when_deleted() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.tell(ClientMsg::DeleteChat { id: home.clone() });
    let items = w.companions_where(|items| items[0].companion.home.as_deref().is_some_and(|h| h != home));
    let again = items[0].companion.home.clone().unwrap();
    let row = w.store().chat(&again).unwrap().expect("its new home chat");
    assert_eq!((row.origin.as_deref(), row.title.as_str()), (Some("companion:wren"), "Wren"));
    assert!(w.store().chat(&home).unwrap().is_none());
    let logs = w.engine.probe(|e| e.companions.logs.len());
    assert!(w.activity("nobody").is_empty());
    assert_eq!(w.engine.probe(|e| e.companions.logs.len()), logs, "no log for a made-up id");
}

/// Deleting a companion keeps its files and home chat (as an ordinary chat); its computer
/// becomes an ordinary project; its work chats go unless kept.
#[test]
fn deleting_a_companion_keeps_its_files_and_home_chat() {
    let mut w = World::new();
    let v = w.save_companion(wren());
    let (home, project) = (v.companion.home.clone().unwrap(), v.companion.project.clone().unwrap());
    w.model.says("Nothing new.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.activity_has("wren", "quiet");
    let work = w.activity("wren").iter().find(|i| i.kind == "woke").and_then(|i| i.chat.clone()).unwrap();
    let files = w.home.path().join("companions").join("wren").join("files");
    std::fs::write(files.join("keep.md"), "mine").unwrap();
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: false, forget: false });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == work).then_some(()));
    w.companions_where(<[CompanionView]>::is_empty);
    assert_eq!(w.store().chat(&home).unwrap().unwrap().origin, None, "an ordinary chat now");
    assert!(files.join("keep.md").exists(), "files stay");
    let ws = w.wait(|m| match m {
        ServerMsg::Workspaces { items, .. } => items.iter().find(|x| x.id == project).cloned(),
        _ => None,
    });
    assert_eq!(ws.companion, None, "an ordinary project");
}
