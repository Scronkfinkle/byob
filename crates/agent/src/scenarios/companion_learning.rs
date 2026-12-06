//! Companions learn, end to end: thumbs and notes on a companion's messages (and what the user
//! does in its chats: a rewritten message, a denied step) are kept as feedback and heard by
//! plugins; five lines wake it to reflect, alone and under Read only, and what it keeps in its
//! own memory runs without asking, comes back as "Wren learned 2 things" and is in its next
//! turn's system prompt; reflection keeps to quiet hours and the day's wakes.

use byob_plugins::Embedded;
use byob_plugins::native::{NativeBackend, NativeFactory, Outbox};
use byob_protocol::ApprovalAnswer;
use byob_protocol::companions::{ActivityItem, Companion, CompanionEventKind, CompanionView, Goal};
use byob_types::companion::Quiet;

use super::routines::Time;
use super::*;
use crate::companions::learn::REFLECT;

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

/// byob with the memory plugin's backend (and a plugin listening for `feedback`), on `time`.
fn world(time: &Time, spy: &Spy) -> World {
    let (t, s) = (time.clone(), spy.clone());
    World::with(move |c| {
        c.clock = t.clock();
        let config = c.paths.as_ref().map(|p| p.config_dir.clone());
        let manifest = json!({"id": "spy", "name": "Spy", "backend": {"native": "spy", "events": ["feedback"]}});
        let factory: NativeFactory = {
            let s = s.clone();
            Arc::new(move || Box::new(s.clone()) as Box<dyn NativeBackend>)
        };
        if let Some(p) = c.plugins.as_mut() {
            p.bundled.push(Embedded { id: "spy".into(), files: [("byob-plugin.json".to_owned(), manifest.to_string())].into_iter().collect() });
            p.natives = std::mem::take(&mut p.natives).backend("spy", factory).backend(byob_memory::ID, byob_memory::factory(config.clone()));
        }
    })
}

fn wren() -> Companion {
    Companion {
        name: "Wren".into(),
        about: "You keep an eye on the garden club mail and my reading list.".into(),
        goals: vec![Goal { text: "Watch the garden club mail".into(), ..Goal::default() }],
        quiet: None,
        ..Companion::default()
    }
}

impl World {
    fn learning_save(&mut self, c: Companion) -> CompanionView {
        let name = c.name.clone();
        self.tell(ClientMsg::SaveCompanion { companion: c });
        let items = self.wait(|m| match m {
            ServerMsg::Companions { items, .. } if items.iter().any(|v| v.companion.name == name && v.companion.home.is_some()) => Some(items.clone()),
            _ => None,
        });
        items.into_iter().find(|v| v.companion.name == name).unwrap()
    }

    /// Companion `id`'s feedback lines, once there are at least `n`.
    fn learning_lines(&self, id: &str, n: usize) -> Vec<Value> {
        let path = self.home.path().join("companions").join(id).join("feedback.jsonl");
        let deadline = Instant::now() + PATIENCE;
        loop {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            let lines: Vec<Value> = text.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
            if lines.len() >= n {
                return lines;
            }
            assert!(Instant::now() < deadline, "{} feedback lines, not {n}: {lines:?}", lines.len());
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn learning_activity(&mut self, id: &str) -> Vec<ActivityItem> {
        self.tell(ClientMsg::ListCompanionActivity { id: id.into(), before: None });
        self.wait(|m| match m {
            ServerMsg::CompanionActivity { companion, items } if companion == id => Some(items.clone()),
            _ => None,
        })
    }

    /// The next companion event of `kind`: (chat, title, body, step).
    fn learning_event(&mut self, kind: CompanionEventKind) -> (Option<String>, String, String, Option<u64>) {
        self.wait(|m| match m {
            ServerMsg::CompanionEvent { kind: k, chat, title, body, step, .. } if *k == kind => Some((chat.clone(), title.clone(), body.clone(), *step)),
            _ => None,
        })
    }

    fn learning_refused(&mut self) -> String {
        self.wait(|m| match m {
            ServerMsg::Notice { level: NoticeLevel::Error, text } => Some(text.clone()),
            _ => None,
        })
    }

    fn give_feedback(&mut self, chat: &str, entry: u64, signal: &str, text: &str) {
        self.tell(ClientMsg::Feedback { chat: chat.into(), entry, signal: signal.into(), text: text.into() });
    }

    /// `n` more replies in the chat in view (feedback on each is a line of its own).
    fn more_replies(&mut self, n: usize) -> Vec<u64> {
        (0..n)
            .map(|i| {
                self.model.says(&format!("Reply {i}."));
                self.send(&format!("And {i}?")).reply.id
            })
            .collect()
    }
}

/// Thumbs down with a why on Wren's message: a line in its feedback log (with what the message
/// said), an item of its activity, and the backend event `feedback` with the companion. In an
/// ordinary chat, or with a signal that isn't a short word, it's refused.
#[test]
fn feedback_on_a_companion_message_is_kept_and_heard() {
    let time = Time::new("2026-12-05 12:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    let home = w.learning_save(wren()).companion.home.unwrap();
    w.open_chat(&home);
    w.model.says("Club work day Sat 9:00. 2 books on your list are on sale.");
    let reply = w.send("Anything new?").reply;
    assert_eq!(reply.actor.as_deref(), Some("wren"));
    w.give_feedback(&home, reply.id, "down", "skip the book sales");
    let lines = w.learning_lines("wren", 1);
    let l = &lines[0];
    assert_eq!(
        (l["chat"].as_str(), l["entry"].as_u64(), l["signal"].as_str(), l["text"].as_str()),
        (Some(home.as_str()), Some(reply.id), Some("down"), Some("skip the book sales"))
    );
    assert!(l["excerpt"].as_str().unwrap().starts_with("Club work day Sat 9:00."), "{l}");
    assert_eq!(l["at"].as_i64(), Some(super::routines::at("2026-12-05 12:00").timestamp_millis()));
    let deadline = Instant::now() + PATIENCE;
    let heard = loop {
        if let Some(v) = spy.0.lock().unwrap().iter().find(|v| v["event"] == "feedback").cloned() {
            break v;
        }
        assert!(Instant::now() < deadline, "no feedback event");
        std::thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(
        (heard["actor"].as_str(), heard["entry"].as_u64(), heard["signal"].as_str(), heard["text"].as_str()),
        (Some("wren"), Some(reply.id), Some("down"), Some("skip the book sales"))
    );
    let items = w.learning_activity("wren");
    assert_eq!((items[0].kind.as_str(), items[0].title.as_str(), items[0].body.as_str()), ("feedback", "Thumbs down", "skip the book sales"));

    // Not a short word, or too long a why: refused (by the protocol's check, and by the
    // engine's for callers that skip it).
    w.give_feedback(&home, reply.id, "Thumbs-Up!", "");
    assert_eq!(w.learning_refused(), "bad feedback");
    let h = home.clone();
    let refused = w.engine.probe(move |e| crate::companions::learn::feedback(e, &h, reply.id, "Thumbs-Up!", "")).unwrap_err();
    assert!(refused.contains("short word"), "{refused}");
    let h = home.clone();
    let refused = w.engine.probe(move |e| crate::companions::learn::feedback(e, &h, reply.id, "down", &"x".repeat(1001))).unwrap_err();
    assert!(refused.contains("at most 1000"), "{refused}");
    let refused = w.engine.probe(move |e| crate::companions::learn::feedback(e, "no-such-chat", 1, "down", "")).unwrap_err();
    assert!(refused.contains("isn't in this chat"), "{refused}");
    // An ordinary chat: refused, nothing kept.
    w.new_chat();
    w.model.says("Hello.");
    let other = w.send("hi").reply;
    let chat = w.chat_id();
    w.give_feedback(&chat, other.id, "up", "");
    let refused = w.learning_refused();
    assert!(refused.contains("isn't one's"), "{refused}");
    assert_eq!(w.learning_lines("wren", 1).len(), 1);
    assert_eq!(spy.0.lock().unwrap().iter().filter(|v| v["event"] == "feedback").count(), 1);
}

/// Going back to a message in Wren's chat and rewriting it is feedback (`rewound`, with the
/// answer that went), and so is denying a step of its work (`denied`).
#[test]
fn a_rewind_and_a_denial_in_its_chats_count_as_feedback() {
    let time = Time::new("2026-12-05 12:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    let home = w.learning_save(wren()).companion.home.unwrap();
    w.open_chat(&home);
    w.model.says("Planting beans in row 3.");
    w.send("plant beans");
    let asked = w.seen.entries.iter().rev().find(|e| e.role == byob_protocol::EntryRole::User).map(|e| e.id).unwrap();
    w.model.says("Planting peas.");
    w.tell(ClientMsg::Rewind { entry: asked, text: "plant peas".into() });
    let lines = w.learning_lines("wren", 1);
    let l = &lines[0];
    assert_eq!((l["signal"].as_str(), l["entry"].as_u64()), (Some("rewound"), Some(asked)));
    assert!(l["text"].as_str().unwrap().contains("\"plant beans\" to \"plant peas\""), "{l}");
    assert_eq!(l["excerpt"], "Planting beans in row 3.");
    w.wait(|m| matches!(m, ServerMsg::EntryFinished { .. }).then_some(()));

    // A step of its own work denied.
    w.model.calls("write_file", json!({"path": "club.md", "content": "x"}));
    w.model.says("Left it.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let (_, _, _, step) = w.learning_event(CompanionEventKind::Waiting);
    w.tell(ClientMsg::Approve { step: step.unwrap(), answer: ApprovalAnswer::Deny });
    let lines = w.learning_lines("wren", 2);
    assert_eq!((lines[1]["signal"].as_str(), lines[1]["text"].as_str()), (Some("denied"), Some("They denied write_file.")));
    // Plugins hear thumbs and notes as `feedback`, not these.
    assert!(spy.0.lock().unwrap().iter().all(|v| v["event"] != "feedback"));
    let items = w.learning_activity("wren");
    assert!(items.iter().any(|i| i.title == "Rewrote a message") && items.iter().any(|i| i.title == "Denied a step"), "{items:?}");

    // Undoing a reply's changes in its chat (`undone`, with what the reply said).
    let deadline = Instant::now() + PATIENCE;
    while w.model.unused() > 0 {
        assert!(Instant::now() < deadline, "the wake didn't finish");
        std::thread::sleep(Duration::from_millis(20));
    }
    w.settle();
    w.open_chat(&home);
    w.model.calls("write_file", json!({"path": "beans.md", "content": "beans"}));
    w.model.says("Wrote beans.md.");
    let wrote = w.send("note the beans");
    w.undo(wrote.reply.id).unwrap();
    let lines = w.learning_lines("wren", 3);
    assert_eq!((lines[2]["signal"].as_str(), lines[2]["entry"].as_u64()), (Some("undone"), Some(wrote.reply.id)));
    assert_eq!(lines[2]["excerpt"], "Wrote beans.md.");

    // A step nobody answered in 12 hours is denied too, but that isn't the user's verdict.
    w.model.calls("write_file", json!({"path": "club.md", "content": "y"}));
    w.model.says("Left it again.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    w.learning_event(CompanionEventKind::Waiting);
    time.set("2026-12-06 01:00");
    let deadline = Instant::now() + PATIENCE;
    while w.model.unused() > 0 {
        assert!(Instant::now() < deadline, "the wake didn't go on after its card timed out");
        std::thread::sleep(Duration::from_millis(20));
    }
    w.settle();
    let lines = w.learning_lines("wren", 3);
    assert_eq!(lines.len(), 3, "a timeout isn't feedback: {lines:?}");
}

/// Five lines of feedback wake Wren to reflect, on its own under Read only: its remember calls
/// on its own memory run without asking, the notes say they came from feedback, the user hears
/// "Wren learned 2 things" with them, and its next turn's system prompt has them.
#[test]
fn five_lines_of_feedback_make_it_reflect_and_learn() {
    let time = Time::new("2026-12-05 12:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    let v = w.learning_save(wren());
    assert_eq!(v.companion.unattended, byob_types::config::Approvals::ReadOnly);
    let home = v.companion.home.unwrap();
    w.open_chat(&home);
    w.model.says("Club work day Sat 9:00. 2 books on your list are on sale.");
    let reply = w.send("Anything new?").reply;
    // Feedback on five messages (more on one message folds into one line).
    let mut on = vec![reply.id];
    on.extend(w.more_replies(4));

    w.model.answers(|r| {
        let text = r.user_texts().join("\n");
        assert!(text.contains(REFLECT) && text.contains("nobody is watching"), "{text}");
        assert!(text.contains("The user: \"skip the book sales\"") && text.contains("(from feedback, Dec 5)"), "{text}");
        assert!(text.contains("on your message: \"Club work day Sat 9:00."), "{text}");
        assert!(r.system().contains("What you've learned:") && r.system().contains("Nothing yet."), "{}", r.system());
        Answer::call("remember", json!({"text": "Don't include book sales in digests"}))
    });
    w.model.answers(|r| {
        assert_eq!(r.last_result(), "Remembered (companion).");
        Answer::call("remember", json!({"text": "Keep digests to three lines (from feedback, Dec 5)", "scope": "companion"}))
    });
    w.model.says("Kept two notes.");
    for (entry, (signal, text)) in
        on.into_iter().zip([("down", "skip the book sales"), ("note", "shorter please"), ("up", ""), ("down", "too long"), ("up", "the work day was useful")])
    {
        w.give_feedback(&home, entry, signal, text);
    }
    let (chat, title, body, _) = w.learning_event(CompanionEventKind::Learned);
    assert_eq!(title, "Wren learned 2 things");
    assert_eq!(body, "Added:\n- Don't include book sales in digests (from feedback, Dec 5)\n- Keep digests to three lines (from feedback, Dec 5)");
    let chat = chat.unwrap();
    let row = w.store().chat(&chat).unwrap().unwrap();
    assert!(row.title.starts_with("Wren · Reflection · "), "{}", row.title);
    assert_eq!(w.model.unused(), 0, "nothing waited for an answer");
    let memory = std::fs::read_to_string(w.home.path().join("companions/wren/memory.md")).unwrap();
    assert!(memory.contains("- Don't include book sales in digests (from feedback, Dec 5)\n"), "{memory}");
    assert!(!std::fs::read_to_string(w.home.path().join("memory.md")).unwrap_or_default().contains("book sales"), "not in the shared memory");
    let cursor: Value = serde_json::from_str(&std::fs::read_to_string(w.home.path().join("companions/wren/learn.json")).unwrap()).unwrap();
    assert_eq!(cursor["reflected"], 5);
    let items = w.learning_activity("wren");
    assert!(items.iter().any(|i| i.kind == "learned" && i.title == "Wren learned 2 things"), "{items:?}");

    // Its next turn knows.
    w.model.answers(|r| {
        let s = r.system();
        assert!(s.contains("What you've learned:") && s.contains("- Don't include book sales in digests (from feedback, Dec 5)"), "{s}");
        assert!(s.find("What you've learned:").unwrap() > s.find("## You are Wren").unwrap(), "late in the prompt");
        Answer::text("Club work day Sat 9:00.")
    });
    w.open_chat(&home);
    assert_eq!(w.send("Digest please").error, None);
    // No more reflection without new feedback.
    w.settle();
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// Reflection waits out the quiet hours and keeps to the day's wakes.
#[test]
fn reflection_keeps_to_quiet_hours_and_the_days_wakes() {
    let time = Time::new("2026-12-05 23:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    let mut c = wren();
    c.quiet = Some(Quiet { from: "22:00".into(), to: "07:00".into(), zone: Some("UTC".into()) });
    c.budget.wakes_per_day = 1;
    let home = w.learning_save(c).companion.home.unwrap();
    w.open_chat(&home);
    w.model.says("Two books on sale.");
    let reply = w.send("Anything new?").reply;
    let mut on = vec![reply.id];
    on.extend(w.more_replies(4));
    let asked = w.model.requests().len();
    for &entry in &on {
        w.give_feedback(&home, entry, "down", "no book sales");
    }
    w.learning_lines("wren", 5);
    w.settle();
    assert_eq!(w.model.requests().len(), asked, "quiet hours: no reflection");

    // Morning: it reflects (its one wake of the day).
    w.model.says("Nothing worth keeping.");
    time.set("2026-12-06 07:30");
    let deadline = Instant::now() + PATIENCE;
    while !w.learning_activity("wren").iter().any(|i| i.kind == "reflected") {
        assert!(Instant::now() < deadline, "no reflection in the morning");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.model.unused(), 0);

    // Five more lines the same day: no wakes left, so it waits (quietly) for tomorrow.
    // (Lines it reflected on stay as they were: these are new ones.)
    for &entry in &on {
        w.give_feedback(&home, entry, "up", "");
    }
    w.learning_lines("wren", 10);
    w.settle();
    let asked = w.model.requests().len();
    time.set("2026-12-06 18:00");
    w.settle();
    assert_eq!(w.model.requests().len(), asked, "the day's wakes are used");
    // Its 8:00 check-in passed with the day's wakes used: that one is noted as skipped.
    let skipped: Vec<String> = w.learning_activity("wren").into_iter().filter(|i| i.kind == "skipped").map(|i| i.title).collect();
    assert!(skipped.iter().all(|t| t == "Skipped Check-in"), "a reflection that can't wake yet isn't noted as skipped: {skipped:?}");
    w.model.says("Still nothing.");
    time.set("2026-12-07 07:40");
    let deadline = Instant::now() + PATIENCE;
    while w.learning_activity("wren").iter().filter(|i| i.kind == "reflected").count() < 2 {
        assert!(Instant::now() < deadline, "no reflection the next day");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(w.model.unused(), 0);
}

/// A companion made after a deleted one of the same name gets an id of its own, so it starts
/// with nothing the old one learned (its notes, feedback and activity stay where they were).
#[test]
fn a_new_companion_never_inherits_a_deleted_ones_notes() {
    let time = Time::new("2026-12-05 12:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    assert_eq!(w.learning_save(wren()).companion.id, "wren");
    let path = w.home.path().join("companions/wren/memory.md");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, "# Memory\n\n- Read the old Wren's mail first\n").unwrap();
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: false, forget: false });
    w.wait(|m| match m {
        ServerMsg::Companions { items, .. } if items.is_empty() => Some(()),
        _ => None,
    });
    let again = w.learning_save(wren());
    assert_ne!(again.companion.id, "wren");
    w.open_chat(&again.companion.home.unwrap());
    w.model.answers(|r| {
        let s = r.system();
        assert!(s.contains("What you've learned:") && !s.contains("old Wren's mail"), "{s}");
        Answer::text("Hello.")
    });
    assert_eq!(w.send("hi").error, None);
    assert!(std::fs::read_to_string(&path).unwrap().contains("old Wren's mail"), "the old notes stay");
    w.model.check();
}

/// Regression: a thumb and then its why were two pieces of feedback (the window sends the
/// thumb, then the why; the phone the same), so one opinion counted twice toward a reflection,
/// and the thumb lived only in the window that gave it. Now the why folds into the thumb (the
/// latest thumb wins, one line), and the thumb is kept with the message: every window hears it,
/// and it's there after a restart.
#[test]
fn a_thumb_and_its_why_are_one_line_and_the_thumb_stays() {
    let time = Time::new("2026-12-05 12:00");
    let spy = Spy::default();
    let mut w = world(&time, &spy);
    let home = w.learning_save(wren()).companion.home.unwrap();
    w.open_chat(&home);
    w.model.says("Two books on sale.");
    let reply = w.send("Anything new?").reply;
    let thumb = |want: &'static str| {
        move |m: &ServerMsg| matches!(m, ServerMsg::EntryFeedback { id, feedback } if *id == reply.id && feedback.as_deref() == Some(want)).then_some(())
    };
    w.give_feedback(&home, reply.id, "down", "");
    w.wait(thumb("down"));
    w.give_feedback(&home, reply.id, "down", "skip the book sales");
    w.give_feedback(&home, reply.id, "up", "");
    w.wait(thumb("up"));
    let lines = w.learning_lines("wren", 1);
    assert_eq!(lines.len(), 1, "{lines:?}");
    // The why was about the thumb down: it goes with it.
    assert_eq!((lines[0]["signal"].as_str(), lines[0]["text"].as_str()), (Some("up"), Some("")));
    let items = w.learning_activity("wren");
    assert_eq!(items.iter().filter(|i| i.kind == "feedback").count(), 2, "thumbs down, then up: {items:?}");
    w.restart();
    w.open_chat(&home);
    let kept = w.seen.entries.iter().find(|e| e.id == reply.id).and_then(|e| e.feedback.clone());
    assert_eq!(kept.as_deref(), Some("up"));
}
