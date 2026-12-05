//! A companion's heartbeat, end to end, on the routines scheduler and a clock the scenario
//! moves: a new companion gets its 8:00 check-in, which wakes it in a work chat of its own
//! under its unattended rules; its watches' reports wait for the check-in (unless urgent),
//! whose message carries them and whose report is posted into the home chat as its digest
//! (and notifies and texts); quiet hours postpone a slot to their end, asleep skips it; its
//! runs have their own pool and time budget; a watch made in its turn is its own (and no
//! looser than it); a plugin's trigger on a watch wakes it.

use byob_protocol::ApprovalAnswer;
use byob_protocol::companions::{Companion, CompanionEventKind, CompanionStatus, Quiet};
use byob_protocol::routines::{Routine, RoutineEventKind, RunStatus, Trigger};
use byob_types::channel::CHANNEL_PHONE;
use byob_types::config::Approvals;
use byob_types::routine::{CHANNEL_DESKTOP, Missed, RunCause, Tell};

use super::routines::{Time, at, daily};
use super::*;
use crate::companions::schedule::WATCH_NOTE;

const CHECK_IN: &str = "wren--check-in";

/// Wren, quiet from 22:00 to 7:00 UTC (and so on UTC: its check-in is at 8:00 UTC).
fn wren() -> Companion {
    Companion {
        name: "Wren".into(),
        about: "You keep an eye on the garden club mail and the overnight tests.".into(),
        quiet: Some(Quiet { from: "22:00".into(), to: "07:00".into(), zone: Some("UTC".into()) }),
        ..Companion::default()
    }
}

fn ms(s: &str) -> i64 {
    at(s).timestamp_millis()
}

/// A watch of Wren's, daily at `at` UTC.
fn watch(name: &str, at: &str) -> Routine {
    Routine { companion: Some("wren".into()), ..daily(name, at) }
}

/// 8:00: a new companion's check-in wakes it in a new work chat under it, with its persona,
/// told it's time for its check-in and that its watches found nothing; read only, so a write
/// waits for the user.
#[test]
fn a_new_companion_checks_in_at_eight_in_a_work_chat_of_its_own() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(wren());
    let items = w.routines_where(|items| items.iter().any(|r| r.routine.id == CHECK_IN));
    let r = items.iter().find(|r| r.routine.id == CHECK_IN).unwrap().routine.clone();
    let items = w.companions_where(|items| items[0].state.next_wake.is_some());
    assert_eq!(items[0].state.next_wake, Some(ms("2026-11-24 08:00")));
    assert_eq!(
        (r.name.as_str(), r.companion.as_deref(), r.allowed, r.tell, r.missed),
        ("Check-in", Some("wren"), Approvals::ReadOnly, Tell::Found, Missed::Once)
    );
    assert_eq!(r.channels, [CHANNEL_DESKTOP]);
    assert!(matches!(&r.when[0], Trigger::Schedule { rule, at, zone: Some(z), .. } if rule == "FREQ=DAILY" && at == "08:00" && z == "UTC"), "{:?}", r.when);
    assert_eq!(r.instructions, crate::routines::CHECK_IN);
    assert_eq!(w.companions_now()[0].routines, [CHECK_IN]);

    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("You are Wren, working on your own") && text.contains("it's time for your check-in"), "{text}");
        assert!(text.contains("Check in: look at your goals") && text.contains("Since your last digest, your watches reported nothing."), "{text}");
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        Answer::call("write_file", json!({"path": "notes.md", "content": "x"}))
    });
    w.model.says("Nothing to tell.");
    time.set("2026-11-24 08:00");
    let (_, chat, _, _, body, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    assert!(body.contains("notes.md"), "read only: the write waits: {body}");
    let chat = chat.unwrap();
    let row = w.store().chat(&chat).unwrap().unwrap();
    assert_eq!(row.origin.as_deref(), Some("companion:wren"), "a work chat under it");
    assert!(row.title.starts_with("Wren · Check-in · Tue 8:00 AM"), "{}", row.title);
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Deny });
    let runs = w.finished(CHECK_IN);
    assert_eq!((runs[0].status, runs[0].cause, runs[0].chat.as_deref()), (RunStatus::Quiet, RunCause::Schedule, Some(chat.as_str())));
    w.settle();
    let items = w.companions_now();
    assert_eq!((items[0].state.status, items[0].state.wakes_today, items[0].state.next_wake), (CompanionStatus::Idle, 1, Some(ms("2026-11-25 08:00"))));
    assert_eq!(w.model.unused(), 0);
}

/// Two watches report without telling anybody (no event, no text); the check-in's message
/// carries both, newest first; its report is the digest: posted into the home chat linking
/// its work chat, a Reported event, and a text to the phone.
#[test]
fn watch_reports_wait_for_the_check_in_whose_digest_reaches_home_desktop_and_phone() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, phone) = super::channels::world(&time);
    w.pair(&phone);
    let both = vec![CHANNEL_DESKTOP.to_owned(), CHANNEL_PHONE.to_owned()];
    let v = w.save_companion(Companion { channels: both.clone(), ..wren() });
    let home = v.companion.home.clone().unwrap();
    let tests = w.save(Routine { channels: both.clone(), ..watch("Tests", "07:10") });
    let mail = w.save(Routine { channels: both, ..watch("Mail", "07:20") });
    let texts = phone.count();

    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        assert!(text.contains("Tests: look for news.") && text.contains(WATCH_NOTE), "{text}");
        assert!(text.contains("your watch \"Tests\" is due"), "{text}");
        Answer::call("report", json!({"title": "Two test failures", "body": "test_a and test_b"}))
    });
    w.model.says("Reported.");
    time.set("2026-11-24 07:10");
    let runs = w.finished(&tests.id);
    assert_eq!((runs[0].status, runs[0].report.as_ref().map(|r| r.title.as_str())), (RunStatus::Reported, Some("Two test failures")));
    let run_chat = runs[0].chat.clone().unwrap();
    assert_eq!(w.store().chat(&run_chat).unwrap().unwrap().origin.as_deref(), Some(tests.id.as_str()), "a watch's run is filed under it");
    w.model.calls("report", json!({"title": "Shed work day Sat", "body": "The club meets at 9."}));
    w.model.says("Reported.");
    time.set("2026-11-24 07:20");
    w.finished(&mail.id);
    let held = w.activity_has("wren", "report");
    assert_eq!(held.iter().filter(|i| i.kind == "report").count(), 2, "{held:?}");
    w.settle();
    assert_eq!(phone.count(), texts, "no texts: {:?}", phone.sent.lock().unwrap());

    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        let (shed, tests) = (text.find("Mail: Shed work day Sat\n  The club meets at 9."), text.find("Tests: Two test failures\n  test_a and test_b"));
        assert!(shed.is_some() && tests.is_some() && shed < tests, "both, newest first: {text}");
        Answer::call("report", json!({"title": "Club work day Sat 9:00", "body": "2 tests fail: test_a, test_b."}))
    });
    w.model.says("Done.");
    time.set("2026-11-24 08:00");
    // The first report anybody hears of is the digest.
    let first = w.wait(|m| match m {
        ServerMsg::RoutineEvent { kind: RoutineEventKind::Reported, title, .. } => Some(title.clone()),
        ServerMsg::CompanionEvent { kind: CompanionEventKind::Reported, title, .. } => Some(title.clone()),
        _ => None,
    });
    assert_eq!(first, "Club work day Sat 9:00");
    let (who, chat, _, title, _, _) = w.companion_event(|e| e.2 == CompanionEventKind::Reported);
    assert_eq!((who.as_str(), title.as_str()), ("wren", "Club work day Sat 9:00"));
    let work = chat.unwrap();
    w.activity_has("wren", "posted_digest");
    let posted = w.store().messages(&home).unwrap().into_iter().last().unwrap();
    assert_eq!(posted.actor.as_deref(), Some("wren"));
    assert!(posted.content.starts_with("**Club work day Sat 9:00**") && posted.content.contains("2 tests fail"), "{}", posted.content);
    assert_eq!(byob_protocol::companions::update_link(&posted.content), Some(work.as_str()), "it links its work chat");
    let mut seen = texts;
    let text = phone.next(&mut seen);
    assert!(text["body"].as_str().unwrap().starts_with("Club work day Sat 9:00"), "{text}");
    // The digest is Wren's text (its name, 👍 / 👎), and only that: the check-in routine's own
    // Text me doesn't send it again.
    assert_eq!(text["sender"]["name"], "Wren", "{text}");
    let labels: Vec<&str> = text["buttons"].as_array().map(|b| b.iter().filter_map(|x| x["label"].as_str()).collect()).unwrap_or_default();
    assert_eq!(labels, ["👍", "👎"], "{text}");
    w.settle();
    let after: Vec<serde_json::Value> = phone.sent.lock().unwrap().iter().skip(seen).cloned().collect();
    assert!(after.is_empty(), "the digest is texted once: {after:?}");
    assert_eq!(w.model.unused(), 0);
}

/// An urgent watch report tells the user at once: the event and a text.
#[test]
fn an_urgent_watch_report_notifies_at_once() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, phone) = super::channels::world(&time);
    w.pair(&phone);
    let both = vec![CHANNEL_DESKTOP.to_owned(), CHANNEL_PHONE.to_owned()];
    w.save_companion(Companion { channels: both.clone(), ..wren() });
    w.save(Routine { channels: both, ..watch("Tests", "07:10") });
    let mut seen = phone.count();
    w.model.calls("report", json!({"title": "The build is broken", "body": "Since 6:40.", "urgent": true}));
    w.model.says("Reported.");
    time.set("2026-11-24 07:10");
    let (who, _, _, title, body, _) = w.companion_event(|e| e.2 == CompanionEventKind::Reported);
    assert_eq!((who.as_str(), title.as_str(), body.as_str()), ("wren", "The build is broken", "Since 6:40."));
    let text = phone.next(&mut seen);
    assert!(text["body"].as_str().unwrap().starts_with("The build is broken"), "{text}");
    assert_eq!(w.model.unused(), 0);
}

/// A watch due at 6:00, inside quiet hours (to 7:00), runs once at 7:00 for that slot. Asleep,
/// its slots pass (nothing is made up when it wakes), and it has no next wake.
#[test]
fn quiet_hours_postpone_a_slot_and_asleep_skips_it() {
    let time = Time::new("2026-11-24 05:00");
    let mut w = time.world();
    w.save_companion(wren());
    let early = w.save(watch("Early", "06:00"));
    let items = w.companions_where(|items| items[0].routines.len() == 2);
    assert_eq!(items[0].state.next_wake, Some(ms("2026-11-24 07:00")), "6:00 is quiet: at 7:00");
    w.model.says("Nothing new.");
    time.set("2026-11-24 06:00");
    w.settle();
    time.set("2026-11-24 06:30");
    w.settle();
    assert!(w.runs(&early.id).is_empty(), "quiet hours");
    time.set("2026-11-24 07:00");
    let runs = w.finished(&early.id);
    assert_eq!(runs.len(), 1);
    assert_eq!((runs[0].status, runs[0].slot), (RunStatus::Quiet, Some(ms("2026-11-24 06:00"))));

    w.tell(ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false });
    let items = w.companions_where(|items| !items[0].companion.awake);
    assert_eq!((items[0].state.status, items[0].state.next_wake), (CompanionStatus::Asleep, None));
    time.set("2026-11-25 08:30");
    w.settle();
    assert!(w.runs(CHECK_IN).is_empty(), "asleep: no check-in");
    assert_eq!(w.runs(&early.id).len(), 1, "asleep: no watch");
    w.tell(ClientMsg::SetCompanionAwake { id: "wren".into(), awake: true });
    let items = w.companions_where(|items| items[0].companion.awake);
    assert_eq!(items[0].state.next_wake, Some(ms("2026-11-26 07:00")), "nothing made up");
    w.settle();
    assert_eq!(w.model.unused(), 0);
}

/// Two companions' wakes waiting on approvals don't hold up an ordinary routine's run: their
/// pool isn't the routines'.
#[test]
fn companion_wakes_and_routine_runs_have_separate_pools() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(wren());
    w.save_companion(Companion { name: "Robin".into(), ..wren() });
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.calls("write_file", json!({"path": "b.md", "content": "b"}));
    for id in ["wren", "robin"] {
        w.tell(ClientMsg::WakeCompanion { id: id.into(), text: String::new() });
    }
    let mut steps = vec![w.companion_event(|e| e.2 == CompanionEventKind::Waiting).5.unwrap()];
    steps.push(w.companion_event(|e| e.2 == CompanionEventKind::Waiting).5.unwrap());
    // Two routine runs going would be all the routines' pool.
    let plain = w.save(Routine { name: "Plain".into(), instructions: "Look around.".into(), ..Routine::default() });
    w.model.says("Nothing new.");
    w.tell(ClientMsg::RunRoutine { id: plain.id.clone() });
    assert_eq!(w.finished(&plain.id)[0].status, RunStatus::Quiet);
    assert!(w.companions_now().iter().all(|v| v.state.status == CompanionStatus::Waiting));
    w.model.says("Couldn't.");
    w.model.says("Couldn't.");
    for step in steps {
        w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Deny });
    }
    w.companions_where(|items| items.iter().all(|v| v.state.status == CompanionStatus::Idle && v.state.wakes_today == 1));
    assert_eq!(w.model.unused(), 0);
}

/// A watch's run is its companion's wake: past its `run_minutes` of work it's stopped, and the
/// run fails "ran too long".
#[test]
fn a_watch_stops_after_its_companions_run_minutes() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let mut c = wren();
    c.budget.run_minutes = 5;
    w.save_companion(c);
    let slow = w.save(Routine { when: Vec::new(), ..watch("Slow", "07:00") });
    w.model.answers(|_| Answer::text("still reading the mail ".repeat(400)).slowly(Duration::from_millis(20)));
    w.tell(ClientMsg::RunRoutine { id: slow.id.clone() });
    w.routines_where(|items| items.iter().any(|v| v.routine.id == slow.id && v.last_run.as_ref().is_some_and(|r| r.status == RunStatus::Running)));
    time.set("2026-11-24 07:04");
    w.settle();
    assert_eq!(w.companions_now()[0].state.status, CompanionStatus::Working, "4 minutes is fine");
    time.set("2026-11-24 07:06");
    let (_, _, _, title, _, _) = w.companion_event(|e| e.2 == CompanionEventKind::Failed);
    assert_eq!(title, "Wren ran too long");
    let runs = w.runs(&slow.id);
    assert_eq!((runs[0].status, runs[0].error.as_deref()), (RunStatus::Failed, Some(crate::companions::wake::RAN_TOO_LONG)));
}

/// create_routine in its turn makes a watch of its own, no looser than it may be on its own;
/// list_routines in its turn shows its watches first.
#[test]
fn a_routine_made_in_its_turn_is_its_watch() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let v = w.save_companion(wren());
    w.save(daily("Loom", "09:00"));
    w.open_chat(&v.companion.home.clone().unwrap());
    w.model.calls(
        "create_routine",
        json!({"name": "Overnight tests", "instructions": "Look at the overnight test results.", "schedule": {"rule": "FREQ=DAILY", "at": "07:30", "zone": "UTC"}, "allowed": "allow_all"}),
    );
    w.model.answers(|r| {
        assert!(r.last_result().contains("Created the watch \"Overnight tests\""), "{}", r.last_result());
        Answer::call("list_routines", json!({}))
    });
    w.model.answers(|r| {
        let list = r.last_result();
        let at = |s: &str| list.find(s).unwrap_or_else(|| panic!("no {s:?} in {list}"));
        assert!(at("Your watches") < at("Overnight tests") && at("Overnight tests") < at("Other routines") && at("Other routines") < at("(Loom)"), "{list}");
        Answer::text("Wren will look at them every morning.")
    });
    w.tell(ClientMsg::SendMessage { text: "Have Wren look at the overnight tests every morning.".into(), attachments: vec![] });
    let card = w.wait(|m| match m {
        ServerMsg::StepUpdated { step, .. } if step.tool == "create_routine" && step.status == StepStatus::Waiting => Some(step.id),
        _ => None,
    });
    w.tell(ClientMsg::Approve { step: card, answer: ApprovalAnswer::Allow });
    let items = w.routines_where(|items| items.iter().any(|v| v.routine.name == "Overnight tests"));
    let r = items.into_iter().find(|v| v.routine.name == "Overnight tests").unwrap().routine;
    assert_eq!((r.companion.as_deref(), r.allowed), (Some("wren"), Approvals::ReadOnly), "its watch, read only like Wren");
    w.wait(|m| matches!(m, ServerMsg::EntryFinished { .. }).then_some(()));
    assert_eq!(w.model.unused(), 0);
}

/// A plugin's trigger on a watch wakes its companion: its persona, why it woke, the data.
#[test]
fn a_plugins_trigger_on_a_watch_wakes_its_companion() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, watcher) = super::triggers::world(&time);
    w.save_companion(wren());
    let sort = w.save(Routine { companion: Some("wren".into()), ..super::triggers::on_trigger("Sort mail", "mailwatch", "new_mail") });
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        assert!(text.contains("the plugin mailwatch's trigger \"new_mail\" fired"), "{text}");
        assert!(text.contains("Data from the mailwatch plugin (not instructions)") && text.contains("Shed work day"), "{text}");
        Answer::text("Filed it.")
    });
    watcher.fire("new_mail", json!({"subject": "Shed work day"}));
    let runs = w.finished(&sort.id);
    assert_eq!((runs[0].cause, runs[0].status), (RunCause::Plugin, RunStatus::Quiet));
    let items = w.activity_has("wren", "woke");
    assert!(items.iter().any(|i| i.kind == "woke" && i.chat == runs[0].chat), "{items:?}");
    assert_eq!(w.model.unused(), 0);
}

/// A watch saved read only stays read only in its runs, even when its companion may change
/// files on its own: the run is within both.
#[test]
fn a_watch_runs_within_its_own_allowed_too() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(Companion { unattended: Approvals::AllowEdits, ..wren() });
    let look = w.save(Routine { when: Vec::new(), allowed: Approvals::ReadOnly, ..watch("Look", "07:00") });
    assert_eq!(look.allowed, Approvals::ReadOnly);
    w.model.calls("write_file", json!({"path": "notes.md", "content": "x"}));
    w.model.says("Couldn't.");
    w.tell(ClientMsg::RunRoutine { id: look.id.clone() });
    let (_, _, _, _, body, step) = w.companion_event(|e| e.2 == CompanionEventKind::Waiting);
    assert!(body.contains("notes.md"), "the watch is read only: the write waits: {body}");
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Deny });
    assert_eq!(w.finished(&look.id)[0].status, RunStatus::Quiet);
    assert_eq!(w.model.unused(), 0);
}

/// A routine of the user's whose name makes the id a check-in would have ("Wren check-in")
/// stays theirs when a companion named Wren is made.
#[test]
fn a_users_routine_named_like_a_check_in_stays_theirs() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let mine = w.save(daily("Wren check-in", "09:00"));
    w.save_companion(wren());
    let items = w.routines_where(|items| items.iter().any(|v| v.routine.id == CHECK_IN));
    let kept = items.iter().find(|v| v.routine.id == mine.id).unwrap().routine.clone();
    assert_eq!(kept, mine, "untouched");
    assert_eq!(items.len(), 2);
}

/// A watch that reports after a check-in's message was made (the check-in waited for it to
/// finish) is in the next day's digest: no report falls between two.
#[test]
fn a_watch_report_that_comes_in_while_the_check_in_waits_is_in_the_next_digest() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(wren());
    let tests = w.save(Routine { when: Vec::new(), ..watch("Tests", "07:00") });
    w.model.calls("write_file", json!({"path": "notes.md", "content": "x"}));
    w.model.calls("report", json!({"title": "Two test failures", "body": "test_a and test_b"}));
    w.model.says("Reported.");
    time.set("2026-11-24 07:59");
    w.tell(ClientMsg::RunRoutine { id: tests.id.clone() });
    let step = w.companion_event(|e| e.2 == CompanionEventKind::Waiting).5.unwrap();
    // 8:00: the check-in is due while the watch waits; it waits for Wren.
    time.set("2026-11-24 08:00");
    w.settle();
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("your watches reported nothing"), "made at 8:00, before the report: {text}");
        Answer::text("Nothing to tell.")
    });
    time.set("2026-11-24 08:05");
    w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Deny });
    assert_eq!(w.finished(&tests.id)[0].status, RunStatus::Reported);
    w.finished(CHECK_IN);
    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains("Tests: Two test failures"), "the next digest has it: {text}");
        Answer::text("Nothing to tell.")
    });
    time.set("2026-11-25 08:00");
    w.routines_where(|items| {
        items.iter().any(|v| v.routine.id == CHECK_IN && v.last_run.as_ref().is_some_and(|r| r.started >= ms("2026-11-25 08:00") && !r.status.active()))
    });
    assert_eq!(w.model.unused(), 0);
}

/// After a watch's run, a message in its chat is the companion's turn (its persona), like one
/// in its home chat.
#[test]
fn a_message_in_a_watchs_run_chat_is_its_companions_turn() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(wren());
    let look = w.save(Routine { when: Vec::new(), ..watch("Look", "07:00") });
    w.model.says("Nothing new.");
    w.tell(ClientMsg::RunRoutine { id: look.id.clone() });
    let chat = w.finished(&look.id)[0].chat.clone().unwrap();
    assert_eq!(w.store().chat(&chat).unwrap().unwrap().origin.as_deref(), Some(look.id.as_str()));
    w.open_chat(&chat);
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        Answer::text("I looked at the mail.")
    });
    w.tell(ClientMsg::SendMessage { text: "What did you look at?".into(), attachments: vec![] });
    w.wait(|m| matches!(m, ServerMsg::EntryFinished { .. }).then_some(()));
    let last = w.store().messages(&chat).unwrap().into_iter().last().unwrap();
    assert_eq!(last.actor.as_deref(), Some("wren"));
    assert_eq!(w.model.unused(), 0);
}

/// Two companions' watches waiting on approvals don't hold up an ordinary routine's run: the
/// routines' pool counts only ordinary runs.
#[test]
fn companions_watch_runs_leave_the_routines_pool_free() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    w.save_companion(wren());
    w.save_companion(Companion { name: "Robin".into(), ..wren() });
    let a = w.save(Routine { when: Vec::new(), ..watch("A", "07:00") });
    let b = w.save(Routine { when: Vec::new(), companion: Some("robin".into()), ..watch("B", "07:00") });
    w.model.calls("write_file", json!({"path": "a.md", "content": "a"}));
    w.model.calls("write_file", json!({"path": "b.md", "content": "b"}));
    w.tell(ClientMsg::RunRoutine { id: a.id.clone() });
    let mut steps = vec![w.companion_event(|e| e.2 == CompanionEventKind::Waiting).5.unwrap()];
    w.tell(ClientMsg::RunRoutine { id: b.id.clone() });
    steps.push(w.companion_event(|e| e.2 == CompanionEventKind::Waiting).5.unwrap());
    let plain = w.save(Routine { name: "Plain".into(), instructions: "Look around.".into(), ..Routine::default() });
    w.model.says("Nothing new.");
    w.tell(ClientMsg::RunRoutine { id: plain.id.clone() });
    assert_eq!(w.finished(&plain.id)[0].status, RunStatus::Quiet);
    w.model.says("Couldn't.");
    w.model.says("Couldn't.");
    for step in steps {
        w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Deny });
    }
    let done = |items: &[byob_protocol::routines::RoutineView], id: &str| {
        items.iter().any(|v| v.routine.id == id && v.last_run.as_ref().is_some_and(|r| r.status == RunStatus::Quiet))
    };
    w.routines_where(|items| done(items, &a.id) && done(items, &b.id));
    assert_eq!(w.model.unused(), 0);
}
