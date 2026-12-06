//! Always working, end to end, on a clock the scenario moves: between the user's messages a
//! companion plans work of its own from its goals (and the user's recent chats, unless they
//! said no), does it in its own computer without asking, and rests between runs; the user's
//! turn and a check-in come first; on a paid endpoint it works a few times a day within its
//! budget of runs and tokens; quiet hours and Pause stop it; deleting a chat makes it forget
//! what came of it; and it tells the user only what passes a second look.

use byob_protocol::companions::{AgendaStatus, Companion, CompanionEventKind, CompanionStatus, Goal, Pace, Quiet, WorkState};

use super::routines::Time;
use super::*;
use crate::companions::work;

fn world(time: &Time) -> World {
    let t = time.clone();
    World::with(move |c| {
        c.clock = t.clock();
        c.companion_work = true;
    })
}

fn wren() -> Companion {
    Companion {
        name: "Wren".into(),
        about: "You help me with my garden and my shed.".into(),
        goals: vec![Goal { text: "Build the garden shed this spring".into(), ..Goal::default() }],
        quiet: None,
        ..Companion::default()
    }
}

impl World {
    fn work(&self) -> WorkState {
        self.companions_now()[0].work.clone().expect("its work")
    }

    fn seed(&self, title: &str) -> String {
        let title = title.to_owned();
        self.engine.probe(move |e| work::seed(e, "wren", &title))
    }

    /// Save companion `c` with its daily check-in off (so the scenario's clock, moving across
    /// a day, doesn't run one where the machine's time zone puts it).
    fn hire(&mut self, c: Companion) -> byob_protocol::companions::CompanionView {
        let v = self.save_companion(c);
        let id = crate::companions::schedule::check_in_id(&v.companion.id);
        self.tell(ClientMsg::SetRoutineEnabled { id: id.clone(), enabled: false });
        self.routines_where(|items| items.iter().any(|r| r.routine.id == id && !r.routine.enabled));
        v
    }

    /// Wait until the companions as byob sees them now pass `f` (polled, so a list sent while
    /// waiting for something else isn't missed).
    fn until(&mut self, f: impl Fn(&[byob_protocol::companions::CompanionView]) -> bool) -> Vec<byob_protocol::companions::CompanionView> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let items = self.companions_now();
            if f(&items) {
                return items;
            }
            assert!(Instant::now() < deadline, "the companions never got there: {items:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Wait until the model has had `n` requests (a run that started has asked it before the
    /// scenario stops it, so its scripted answer isn't left for the next).
    fn asked(&self, n: usize) {
        let deadline = Instant::now() + PATIENCE;
        while self.model.requests().len() < n {
            assert!(Instant::now() < deadline, "the model was asked {} times, not {n}", self.model.requests().len());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Activity items of `kind`, newest first.
    fn worked(&mut self, kind: &str) -> Vec<byob_protocol::companions::ActivityItem> {
        self.activity("wren").into_iter().filter(|i| i.kind == kind).collect()
    }

    /// Wait until its activity has `n` items of `kind`.
    fn wait_worked(&mut self, kind: &str, n: usize) -> Vec<byob_protocol::companions::ActivityItem> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let items = self.worked(kind);
            if items.len() >= n {
                return items;
            }
            assert!(Instant::now() < deadline, "no {n} {kind} in its activity: {items:?}");
            std::thread::sleep(Duration::from_millis(30));
        }
    }
}

/// With nothing on its agenda it plans (from its goals), then works on what it planned in its
/// own computer (a write runs without asking), records what it found, and rests two minutes
/// between runs on a free endpoint; its next check-in's digest says what came of it.
#[test]
fn it_plans_its_own_work_does_it_in_its_own_computer_and_rests_between_runs() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.settle();
    assert!(w.model.requests().is_empty(), "nothing in its first minute");
    let s = w.work();
    assert_eq!((s.pace, s.free, s.run_budget, s.note.as_str()), (Pace::Always, true, None, "Resting"));
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("Working on: what to do next") && text.contains("your agenda has nothing open"), "{text}");
        assert!(text.contains("writing files there needs no approval"), "{text}");
        assert!(text.contains("running commands waits for the user: this machine can't confine them"), "no sandbox here: {text}");
        assert!(!text.contains("recent chats"), "it has no chats of yours to read: {text}");
        assert!(r.system().contains("Build the garden shed"), "its goals: {}", r.system());
        let tools = r.tools();
        assert!(tools.contains(&"update_agenda".to_owned()) && tools.contains(&"tell_user".to_owned()), "{tools:?}");
        assert!(!tools.contains(&"report".to_owned()) && !tools.contains(&"text_me".to_owned()), "only tell_user reaches you: {tools:?}");
        Answer::call("update_agenda", json!({"op": "add", "title": "Compare shed kit prices", "why": "Goal g1: the shed"}))
    });
    w.model.says("Planned one thing.");
    time.set("2026-11-24 10:02");
    let items = w.until(|items| items[0].agenda.len() == 1 && items[0].state.status == CompanionStatus::Idle);
    let item = items[0].agenda[0].clone();
    assert_eq!((item.id.as_str(), item.status, item.from.as_str(), item.why.as_str()), ("a1", AgendaStatus::Open, "self", "Goal g1: the shed"));
    let planned = w.wait_worked("worked", 1);
    assert_eq!(planned[0].title, "Planned what to do next");
    // It rests between runs.
    w.settle();
    assert_eq!(w.model.requests().len(), 2, "planning asked twice (the tool call, then its last word)");
    assert_eq!(w.work().note, "Resting");
    // Then it works on the item: a write in its own computer runs without asking.
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("Working on: Compare shed kit prices") && text.contains("Why: Goal g1: the shed"), "{text}");
        assert!(r.system().contains("[a1] Compare shed kit prices (doing)"), "its agenda: {}", r.system());
        Answer::call("write_file", json!({"path": "shed.md", "content": "Kit A: 400"}))
    });
    w.model.answers(|r| {
        assert!(r.last_result().contains("shed.md"), "{}", r.last_result());
        Answer::call("update_agenda", json!({"op": "done", "id": "a1", "findings": "Kit A is cheapest at 400."}))
    });
    w.model.says("Compared the kits.");
    time.set("2026-11-24 10:05");
    let items = w.until(|items| items[0].agenda.first().is_some_and(|i| i.status == AgendaStatus::Done));
    assert_eq!(items[0].agenda[0].findings, "Kit A is cheapest at 400.");
    let worked = w.wait_worked("worked", 2);
    assert_eq!((worked[0].title.as_str(), worked[0].body.as_str()), ("Worked on: Compare shed kit prices", "Compared the kits."));
    assert!(w.home.path().join("companions/wren/files/shed.md").exists(), "in its own computer");
    assert!(w.activity("wren").iter().all(|i| i.kind != "waiting"), "nothing waited for you");
    assert_eq!(w.work().runs_today, 2);
    // Its check-in's digest says what came of its work.
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("Your own work since your last digest") && text.contains("Compare shed kit prices (done): Kit A is cheapest at 400."), "{text}");
        Answer::text("Nothing to report.")
    });
    w.tell(ClientMsg::RunRoutine { id: crate::companions::schedule::check_in_id("wren") });
    w.activity_has("wren", "quiet");
    assert_eq!(w.model.unused(), 0);
}

/// The user's turn goes first: it stops the companion's work (the item stays, in progress)
/// and none starts until a while after; then it picks the item up again. A check-in takes the
/// place of its work too.
#[test]
fn your_turn_and_its_check_in_come_before_its_own_work() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.seed("Compare shed kit prices");
    w.model.answers(|_| Answer::text("reading shop pages ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-24 10:02");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(1);
    assert_eq!(w.work().doing.as_deref(), Some("Compare shed kit prices"));
    // You write in another chat: its work stops for you.
    w.new_chat();
    w.model.says("Hello!");
    assert_eq!(w.send("hi").error, None);
    let paused = w.wait_worked("worked", 1);
    assert_eq!(paused[0].status.as_deref(), Some("paused"), "{paused:?}");
    let items = w.until(|items| items[0].state.status == CompanionStatus::Idle);
    assert_eq!((items[0].agenda[0].status, items[0].agenda[0].runs), (AgendaStatus::Doing, 1), "the item stays");
    // Not while you're around.
    time.set("2026-11-24 10:03");
    w.settle();
    assert_eq!(w.model.requests().len(), 2);
    assert_eq!(w.work().note, "Your turn goes first");
    // Later it picks the item up again; then a check-in takes its place.
    w.model.answers(|r| {
        assert!(r.user_texts().join("\n").contains("Working on: Compare shed kit prices"), "{:?}", r.user_texts());
        Answer::text("comparing again ".repeat(300)).slowly(Duration::from_millis(20))
    });
    time.set("2026-11-24 10:06");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(3);
    w.model.answers(|r| {
        assert!(r.user_texts().join("\n").contains("pressed Check in now"), "{:?}", r.user_texts());
        Answer::text("Checked in.")
    });
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.activity_has("wren", "quiet");
    let worked = w.worked("worked");
    assert_eq!(worked.first().and_then(|i| i.status.as_deref()), Some("paused"));
    assert_eq!(w.model.unused(), 0);
    let items = w.companions_now();
    assert_eq!((items[0].agenda[0].runs, items[0].state.wakes_today), (2, 1), "its own work doesn't use its wakes");
}

/// On a paid endpoint it works a few times a day, within its budget of runs, and stops when
/// its tokens for the day run out.
#[test]
fn on_a_paid_endpoint_it_works_a_few_times_a_day_within_its_budget() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.engine.probe(|e| e.companions.work.assume_paid = true);
    let mut c = wren();
    c.budget.work_runs = 2;
    w.hire(c);
    for t in ["Compare kits", "Find a carpenter", "Price the roof"] {
        w.seed(t);
    }
    let s = w.work();
    assert_eq!((s.pace, s.free, s.run_budget, s.token_budget), (Pace::Few, false, Some(2), Some(byob_types::companion::DEFAULT_WORK_TOKENS)));
    w.model.says("Compared.");
    time.set("2026-11-24 10:02");
    w.wait_worked("worked", 1);
    // Three hours apart.
    time.set("2026-11-24 12:00");
    w.settle();
    assert_eq!(w.model.requests().len(), 1);
    let s = w.work();
    assert_eq!((s.note.as_str(), s.next), ("Resting", Some(super::routines::at("2026-11-24 13:02").timestamp_millis())));
    w.model.says("Found one.");
    time.set("2026-11-24 13:03");
    w.wait_worked("worked", 2);
    // Its two runs for the day are used.
    time.set("2026-11-24 17:00");
    w.settle();
    assert_eq!(w.model.requests().len(), 2);
    let s = w.work();
    assert_eq!((s.note.as_str(), s.runs_today, s.tokens_today), ("Out of budget for today", 2, 220));
    // A day later it may work again, until its tokens run out mid-run.
    w.model.answers(|_| Answer::text("pricing roofs ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-25 13:10");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(3);
    w.engine.probe(|e| work::spend(e, "wren", 400_000));
    let stopped = w.wait_worked("worked", 3);
    assert_eq!(stopped[0].status.as_deref(), Some("over_budget"), "{stopped:?}");
    w.settle();
    assert_eq!(w.work().note, "Out of budget for today");
    assert_eq!(w.model.unused(), 0);
}

/// Quiet hours keep it from working; pausing it stops what it's doing.
#[test]
fn quiet_hours_and_pause_stop_its_work() {
    let time = Time::new("2026-11-24 23:00");
    let mut w = world(&time);
    w.hire(Companion { quiet: Some(Quiet { from: "22:00".into(), to: "07:00".into(), zone: Some("UTC".into()) }), ..wren() });
    w.seed("Compare kits");
    time.set("2026-11-24 23:30");
    w.settle();
    assert!(w.model.requests().is_empty());
    assert_eq!(w.work().note, "Quiet hours");
    w.model.answers(|_| Answer::text("reading ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-25 07:05");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(1);
    w.tell(ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false });
    let stopped = w.wait_worked("worked", 1);
    assert_eq!(stopped[0].status.as_deref(), Some("paused"));
    w.until(|items| items[0].state.status == CompanionStatus::Asleep);
    time.set("2026-11-25 08:00");
    w.settle();
    assert_eq!(w.model.requests().len(), 1);
    assert_eq!(w.work().note, "Paused");
}

/// "Learn from my chats": a planning run reads the titles and openings of the user's recent
/// ordinary chats (not its own); an item from one of them, and the planning run that read it,
/// go when that chat is deleted. Turned off, it reads none and can't name one.
#[test]
fn it_learns_from_your_chats_unless_you_say_no_and_forgets_deleted_ones() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.model.says("Sure.");
    w.send("Help me tune my Home Assistant automations for the porch lights");
    let porch = w.chat_id();
    w.new_chat();
    w.model.says("Good question.");
    w.send("What's the best known bound for constant-weight codes A(24,8,6)?");
    let codes = w.chat_id();
    let v = w.hire(wren());
    let home = v.companion.home.clone().unwrap();
    {
        let (porch, codes, home) = (porch.clone(), codes.clone(), home.clone());
        w.model.answers(move |r| {
            let text = r.user_texts().join("\n");
            assert!(
                text.contains("recent chats") && text.contains(&format!("[chat {porch}]")) && text.contains("Home Assistant automations for the porch lights"),
                "{text}"
            );
            assert!(text.contains(&format!("[chat {codes}]")) && text.contains("constant-weight codes"), "{text}");
            assert!(!text.contains(&home), "not its own chats: {text}");
            Answer::call(
                "update_agenda",
                json!({"op": "add", "title": "Draft a dusk automation for the porch lights", "why": "Their Home Assistant chat", "chat": porch}),
            )
        });
    }
    w.model.says("Planned.");
    time.set("2026-11-24 10:05");
    let items = w.until(|items| items[0].agenda.len() == 1 && items[0].state.status == CompanionStatus::Idle);
    assert_eq!((items[0].agenda[0].from.as_str(), items[0].agenda[0].chat.as_deref()), ("chat", Some(porch.as_str())));
    let planning = w.wait_worked("worked", 1)[0].chat.clone().unwrap();
    // The porch chat is deleted: the item goes, and so does the planning run that read it.
    w.tell(ClientMsg::DeleteChat { id: porch.clone() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == planning).then_some(()));
    w.until(|items| items[0].agenda.is_empty());
    // Turned off: it reads none of your chats, and can't name one.
    let mut c = w.companions_now()[0].companion.clone();
    c.learn_chats = false;
    w.tell(ClientMsg::SaveCompanion { companion: c });
    w.until(|items| !items[0].companion.learn_chats);
    {
        let codes = codes.clone();
        w.model.answers(move |r| {
            let text = r.user_texts().join("\n");
            assert!(!text.contains("recent chats") && !text.contains(&codes) && !text.contains("constant-weight"), "{text}");
            Answer::call("update_agenda", json!({"op": "add", "title": "Improve the bound", "chat": codes}))
        });
    }
    w.model.answers(|r| {
        assert!(r.last_result().contains("turned it off"), "{}", r.last_result());
        Answer::text("Nothing then.")
    });
    // (A planning run that found nothing rests a while; this one is the first since.)
    time.set("2026-11-24 13:10");
    w.wait_worked("worked", 2);
    assert!(w.companions_now()[0].agenda.is_empty());
    assert_eq!(w.model.unused(), 0);
}

/// Low noise: what it wants to tell you gets a second look (with your goals and what it
/// learned from your feedback); held, it stays on its page only; passed, it is posted in its
/// home chat and notifies you. Once a run.
#[test]
fn it_tells_you_only_what_passes_a_second_look() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    let v = w.hire(wren());
    let home = v.companion.home.clone().unwrap();
    std::fs::create_dir_all(w.home.path().join("companions/wren")).unwrap();
    std::fs::write(w.home.path().join("companions/wren/memory.md"), "# Memory\n\n- Don't send me sports scores (from feedback, Nov 20)\n").unwrap();
    w.seed("Watch the trains to Leeds");
    w.model.calls("tell_user", json!({"kind": "finding", "title": "Your trip to Oslo", "body": "Flights are cheap this week.", "why": "You travel"}));
    w.model.answers(|r| {
        assert!(r.system().starts_with(work::REVIEW), "{}", r.system());
        assert!(r.system().contains("Build the garden shed") && r.system().contains("Don't send me sports scores"), "{}", r.system());
        assert!(r.tools().is_empty());
        assert!(r.user_texts()[0].contains("Your trip to Oslo"), "{:?}", r.user_texts());
        Answer::text("HOLD\nThe user never mentioned a trip to Oslo.")
    });
    w.model.answers(|r| {
        assert!(r.last_result().contains("Held back"), "{}", r.last_result());
        Answer::text("Kept it to myself.")
    });
    time.set("2026-11-24 10:02");
    let held = w.wait_worked("held", 1);
    assert_eq!((held[0].title.as_str(), held[0].body.as_str()), ("Kept to itself: Your trip to Oslo", "The user never mentioned a trip to Oslo."));
    w.wait_worked("worked", 1);
    assert!(w.store().messages(&home).unwrap().is_empty(), "nothing posted");
    assert_eq!(w.work().held_today, 1);
    // A warning that passes: posted in its home chat, and you hear. A second one that run is
    // refused.
    w.model.calls(
        "tell_user",
        json!({"kind": "warning", "title": "The 9:14 to Leeds is cancelled", "body": "The operator's page lists it cancelled.", "why": "Goal g1"}),
    );
    w.model.says("SEND\nTimely and concrete.");
    w.model.answers(|r| {
        assert!(r.last_result().contains("when this run ends"), "{}", r.last_result());
        Answer::call("tell_user", json!({"kind": "finding", "title": "Also the 10:14", "body": "Late.", "why": "Goal g1"}))
    });
    // (No second look for the second: refused before it.)
    w.model.answers(|r| {
        assert!(r.last_result().contains("already"), "{}", r.last_result());
        Answer::text("Told them.")
    });
    time.set("2026-11-24 10:05");
    let (_, _, _, title, _, _) = w.companion_event(|e| e.2 == CompanionEventKind::Reported);
    assert_eq!(title, "The 9:14 to Leeds is cancelled");
    let deadline = Instant::now() + PATIENCE;
    let posted = loop {
        let msgs = w.store().messages(&home).unwrap();
        if let Some(m) = msgs.last() {
            break m.clone();
        }
        assert!(Instant::now() < deadline, "no post in its home chat");
        std::thread::sleep(Duration::from_millis(20));
    };
    assert!(posted.content.starts_with("**The 9:14 to Leeds is cancelled**"), "{}", posted.content);
    assert_eq!(posted.actor.as_deref(), Some("wren"));
    assert_eq!(w.store().messages(&home).unwrap().len(), 1, "once a run");
    assert_eq!(w.model.unused(), 0);
}

/// A planning run that finds nothing worth doing rests for hours; one that does what it
/// planned in the same run plans again after the usual rest.
#[test]
fn a_planning_run_that_found_nothing_rests_longer() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.model.calls("update_agenda", json!({"op": "add", "title": "Compare shed kit prices", "why": "Goal g1"}));
    w.model.calls("update_agenda", json!({"op": "done", "id": "a1", "findings": "Kit A is cheapest."}));
    w.model.says("Planned and done.");
    time.set("2026-11-24 10:02");
    w.wait_worked("worked", 1);
    assert_eq!(w.model.requests().len(), 3);
    // The usual rest, then it plans again: this time nothing.
    w.model.says("Nothing worth doing now.");
    time.set("2026-11-24 10:05");
    w.wait_worked("worked", 2);
    w.settle();
    let s = w.work();
    assert_eq!((s.note.as_str(), s.next), ("Resting", Some(super::routines::at("2026-11-24 13:05").timestamp_millis())), "three hours");
    assert_eq!(w.model.unused(), 0);
}

/// Where byob's sandbox can't confine commands on this machine (and its computer isn't a
/// container), a command in its own work waits for you like anything outside its computer;
/// where it can, the command runs without asking.
#[test]
fn its_commands_run_alone_only_where_they_are_confined() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.seed("Measure the shed plan");
    w.model.calls("run_command", json!({"command": "echo measured"}));
    time.set("2026-11-24 10:02");
    let waiting = w.activity_has("wren", "waiting");
    assert!(waiting.iter().any(|i| i.kind == "waiting"), "{waiting:?}");
    // Confined (as with the sandbox on Linux and macOS): it runs.
    let mut w = world(&time);
    w.engine.probe(|e| e.companions.work.confined = true);
    w.hire(wren());
    w.seed("Measure the shed plan");
    w.model.calls("run_command", json!({"command": "echo measured"}));
    w.model.answers(|r| {
        assert!(r.last_result().contains("measured"), "{}", r.last_result());
        Answer::text("Measured.")
    });
    time.set("2026-11-24 10:05");
    w.wait_worked("worked", 1);
    assert!(w.activity("wren").iter().all(|i| i.kind != "waiting"), "nothing waited for you");
    assert_eq!(w.model.unused(), 0);
}

/// tell_user is once a run, held or sent: after a hold it can't reword its way past the second
/// look (and no second look runs).
#[test]
fn a_held_message_cant_be_reworded_past_the_second_look() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.seed("Watch the trains to Leeds");
    w.model.calls("tell_user", json!({"kind": "finding", "title": "Trains run today", "body": "All on time.", "why": "Goal g1"}));
    w.model.says("HOLD\nRoutine status.");
    w.model.answers(|r| {
        assert!(r.last_result().contains("Held back"), "{}", r.last_result());
        Answer::call("tell_user", json!({"kind": "warning", "title": "URGENT: trains run today", "body": "All on time!", "why": "Goal g1"}))
    });
    w.model.answers(|r| {
        assert!(r.tools().contains(&"tell_user".to_owned()), "the run itself, not a second look: {:?}", r.tools());
        assert!(r.last_result().contains("once a run"), "{}", r.last_result());
        Answer::text("Kept it.")
    });
    time.set("2026-11-24 10:02");
    w.wait_worked("worked", 1);
    assert_eq!(w.model.requests().len(), 4);
    assert_eq!(w.work().held_today, 1);
    assert_eq!(w.model.unused(), 0);
}

/// What passed the second look reaches you even when the run is stopped afterwards (here by
/// your turn): it was promised for when the run ends.
#[test]
fn what_passed_reaches_you_even_when_the_run_is_stopped() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    let v = w.hire(wren());
    let home = v.companion.home.clone().unwrap();
    w.seed("Watch the trains to Leeds");
    w.model.calls("tell_user", json!({"kind": "warning", "title": "The 9:14 to Leeds is cancelled", "body": "The operator lists it.", "why": "Goal g1"}));
    w.model.says("SEND\nTimely.");
    w.model.answers(|_| Answer::text("checking more trains ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-24 10:02");
    w.asked(3);
    w.new_chat();
    w.model.says("Hello!");
    assert_eq!(w.send("hi").error, None);
    let paused = w.wait_worked("worked", 1);
    assert_eq!(paused[0].status.as_deref(), Some("paused"));
    let deadline = Instant::now() + PATIENCE;
    loop {
        let msgs = w.store().messages(&home).unwrap();
        if let Some(m) = msgs.last() {
            assert!(m.content.starts_with("**The 9:14 to Leeds is cancelled**"), "{}", m.content);
            break;
        }
        assert!(Instant::now() < deadline, "the warning never reached its home chat");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.model.unused(), 0);
}

/// On a paid endpoint what its own work delegates counts against its day's tokens too.
#[test]
fn what_it_delegates_counts_against_its_tokens() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.engine.probe(|e| e.companions.work.assume_paid = true);
    w.hire(wren());
    w.seed("Compare kits");
    w.model.calls("delegate", json!({"task": "Find two shed kits"}));
    w.model.says("Kit A and kit B.");
    w.model.says("Compared.");
    time.set("2026-11-24 10:02");
    w.wait_worked("worked", 1);
    assert_eq!(w.model.requests().len(), 3);
    assert_eq!(w.work().tokens_today, 330, "its two requests and the subagent's, 110 each");
    assert_eq!(w.model.unused(), 0);
}

/// A chat deleted while a planning run that read it is still going: that run's chat goes too,
/// once it has stopped.
#[test]
fn a_run_that_read_a_deleted_chat_goes_once_it_stops() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.model.says("Sure.");
    w.send("Help me tune my Home Assistant automations for the porch lights");
    let porch = w.chat_id();
    w.hire(wren());
    w.model.answers(|_| Answer::text("thinking about porches ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-24 10:05");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(2);
    let planning = w.engine.probe(|e| work::running_chat(e, "wren")).unwrap();
    w.tell(ClientMsg::DeleteChat { id: porch.clone() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == planning).then_some(()));
    assert!(w.store().chat(&planning).unwrap().is_none());
}

/// Deleting everything of a companion while its own work runs: the run that ends afterwards
/// doesn't write its work file (or its activity) back into the folder that went.
#[test]
fn deleting_everything_while_it_works_leaves_no_work_file_behind() {
    let time = Time::new("2026-11-24 10:00");
    let mut w = world(&time);
    w.hire(wren());
    w.seed("Compare kits");
    w.model.answers(|_| Answer::text("comparing kits ".repeat(300)).slowly(Duration::from_millis(20)));
    time.set("2026-11-24 10:02");
    w.until(|items| items[0].state.status == CompanionStatus::Working);
    w.asked(1);
    let data = w.home.path().join("companions").join("wren");
    assert!(data.join("work.json").exists());
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: false, forget: true });
    w.companions_where(<[byob_protocol::companions::CompanionView]>::is_empty);
    let deadline = Instant::now() + PATIENCE;
    while w.engine.probe(|e| !e.turns.is_empty()) {
        assert!(Instant::now() < deadline, "its run never stopped");
        std::thread::sleep(Duration::from_millis(20));
    }
    w.settle();
    assert!(!data.join("work.json").exists(), "its work file came back");
    assert!(!data.join("activity.jsonl").exists(), "its activity came back");
    assert!(w.engine.probe(|e| e.companions.work.agenda("wren").is_empty()));
}

/// Live: a companion with a goal and two chats of yours works on its own against a real model
/// for `BYOB_LIVE_MINUTES` (default 10) and the run is printed (what it planned, did, held and
/// posted). Needs `BYOB_LIVE_URL` (a free local endpoint, it works back to back) and
/// `BYOB_LIVE_MODEL`; run with `--ignored --nocapture`. No code runs here (no `run_command`):
/// it writes files in its own computer, reads the web and plans.
#[test]
#[ignore = "live: needs BYOB_LIVE_URL"]
fn live_it_works_on_its_own() {
    let Ok(url) = std::env::var("BYOB_LIVE_URL") else { return };
    let model = std::env::var("BYOB_LIVE_MODEL").unwrap_or_else(|_| "local".into());
    let minutes: u64 = std::env::var("BYOB_LIVE_MINUTES").ok().and_then(|m| m.parse().ok()).unwrap_or(10);
    let mut w = World::with(move |c| {
        c.inference.base_url.clone_from(&url);
        c.inference.model.clone_from(&model);
        c.companion_work = true;
        c.tools = byob_tools::builtin();
        if let Some(p) = c.plugins.as_mut() {
            p.bundled = bundled_plugins();
            p.bundled.retain(|p| !matches!(p.id.as_str(), "mail" | "calendar"));
        }
    });
    // Talk to the real model (`send` reads the fake one's requests).
    let say = |w: &mut World, text: &str| {
        w.tell(ClientMsg::SendMessage { text: text.into(), attachments: vec![] });
        let mut reply = None;
        w.wait(|m| match m {
            ServerMsg::EntryAdded(e) if e.role == byob_protocol::EntryRole::Assistant => {
                reply = Some(e.id);
                None
            }
            ServerMsg::EntryFinished { id, .. } if Some(*id) == reply => Some(()),
            _ => None,
        });
    };
    let started = Instant::now();
    say(&mut w, "I'm planning a 3x4 m garden shed on a concrete slab. How thick should the slab be, and roughly how much concrete is that?");
    w.new_chat();
    say(&mut w, "My porch lights are on Home Assistant. Can an automation turn them on at sunset and off at 23:00?");
    let v = w.hire(Companion {
        name: "Wren".into(),
        about: "You help me with my house and garden projects: research, plans, checklists.".into(),
        goals: vec![Goal { text: "Get the garden shed built this spring: materials, costs, a build plan".into(), ..Goal::default() }],
        quiet: None,
        ..Companion::default()
    });
    let home = v.companion.home.clone().unwrap();
    let mut last = String::new();
    while started.elapsed() < Duration::from_secs(minutes * 60) {
        std::thread::sleep(Duration::from_secs(15));
        let s = w.work();
        let line = format!("{:?} doing={:?} note={:?} runs={} tokens={} held={}", s.pace, s.doing, s.note, s.runs_today, s.tokens_today, s.held_today);
        if line != last {
            eprintln!("[{:>4}s] {line}", started.elapsed().as_secs());
            last = line;
        }
    }
    let v = w.companions_now().remove(0);
    eprintln!("\n== agenda");
    for i in &v.agenda {
        eprintln!("- {} [{}] {} (from {}, {} runs)\n    why: {}\n    found: {}", i.id, i.status.label(), i.title, i.from, i.runs, i.why, i.findings);
    }
    eprintln!("\n== activity (newest first)");
    for a in w.activity("wren") {
        eprintln!("- {} {} | {} | {}", a.kind, a.status.unwrap_or_default(), a.title, a.body.chars().take(200).collect::<String>());
    }
    eprintln!("\n== home chat");
    for m in w.store().messages(&home).unwrap() {
        eprintln!("- {:?}: {}", m.role, m.content.chars().take(600).collect::<String>());
    }
    let files = w.home.path().join("companions/wren/files");
    eprintln!("\n== its computer: {:?}", std::fs::read_dir(&files).map(|d| d.filter_map(|e| e.ok()).map(|e| e.file_name()).collect::<Vec<_>>()));
    if let Ok(keep) = std::env::var("BYOB_LIVE_KEEP") {
        let _ = std::process::Command::new("cp").arg("-r").arg(w.home.path()).arg(&keep).status();
    }
}
