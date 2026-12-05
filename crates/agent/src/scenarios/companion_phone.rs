//! Companions on My phone, end to end (the fake two-way channel of [`super::channels`]): a
//! companion's own work texts its approvals with its glyph and name and Allow / Deny / "Always
//! for Wren" (Always grants it alone; a must-confirm step has no Always), on a budget of their
//! own so a busy hour of texts can't block them; `@wren` and `/to wren` talk to it in its home
//! chat; a message that isn't for anyone goes to the only companion on the phone, or a picker
//! asks which; a reply while it works steers it; its digests carry 👍 / 👎; quiet hours hold
//! its texts (not its approvals); a channels.json from before companions still reads.

use byob_protocol::companions::{CompanionStatus, CompanionView};
use byob_protocol::routines::Routine;
use byob_types::channel::{APPROVAL_HOURLY_CAP, CHANNEL_PHONE, DAILY_CAP, HOURLY_CAP};
use byob_types::companion::{Companion, Look, Quiet};
use byob_types::routine::CHANNEL_DESKTOP;

use super::channels::{KEY, ME, Phone, world};
use super::routines::{Time, daily};
use super::*;

fn companion(name: &str, glyph: &str, phone: bool) -> Companion {
    let mut channels = vec![CHANNEL_DESKTOP.to_owned()];
    if phone {
        channels.push(CHANNEL_PHONE.to_owned());
    }
    Companion {
        name: name.into(),
        about: format!("You are {name}, and you keep an eye on the garden club mail."),
        look: Look { glyph: glyph.into(), ..Look::default() },
        channels,
        quiet: None,
        ..Companion::default()
    }
}

fn wren() -> Companion {
    companion("Wren", "🐦", true)
}

/// A text's first line (the header, for a companion's: its glyph and name) and the rest.
fn split(m: &Value) -> (String, String) {
    let text = m["text"].as_str().unwrap_or_default();
    match text.split_once("\n\n") {
        Some((h, b)) => (h.to_owned(), b.to_owned()),
        None => (String::new(), text.to_owned()),
    }
}

fn labels(m: &Value) -> Vec<String> {
    m["buttons"].as_array().map(|b| b.iter().filter_map(|x| x["label"].as_str().map(str::to_owned)).collect()).unwrap_or_default()
}

fn button(m: &Value, label: &str) -> String {
    let b = m["buttons"].as_array().and_then(|b| b.iter().find(|x| x["label"] == label)).unwrap_or_else(|| panic!("no {label:?} button: {m}"));
    b["id"].as_str().unwrap().to_owned()
}

fn tap(phone: &Phone, id: &str) {
    phone.says(json!({"type": "inbound", "channel": "chat", "peer": ME, "button": id}));
}

impl World {
    fn companions_until(&mut self, mut f: impl FnMut(&[CompanionView]) -> bool) -> Vec<CompanionView> {
        self.wait(|m| match m {
            ServerMsg::Companions { items, .. } if f(items) => Some(items.clone()),
            _ => None,
        })
    }

    fn add_companion(&mut self, c: Companion) -> CompanionView {
        let name = c.name.clone();
        self.tell(ClientMsg::SaveCompanion { companion: c });
        let items = self.companions_until(|items| items.iter().any(|v| v.companion.name == name && v.companion.home.is_some()));
        items.into_iter().find(|v| v.companion.name == name).unwrap()
    }

    /// Wake companion `id` and wait for that wake to be over (its `n`th today).
    fn wake_through(&mut self, id: &str, n: u32) {
        self.tell(ClientMsg::WakeCompanion { id: id.into(), text: String::new() });
        self.companions_until(|items| items.iter().any(|v| v.companion.id == id && v.state.wakes_today == n && v.state.status == CompanionStatus::Idle));
    }
}

/// A companion working alone wants to write: the phone gets "Wren wants to…" under its glyph
/// and name, with Allow / Deny / Always for Wren; Always grants that tool to Wren alone (no
/// stored grant). A must-confirm step offers no Always. A button for a request that's over
/// says so.
#[test]
fn a_companions_approval_reaches_the_phone_and_always_is_for_it_alone() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    let v = w.add_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.model.calls("write_file", json!({"path": "club.md", "content": "work day Sat"}));
    w.model.says("Wrote it down.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let ask = phone.next(&mut seen);
    let (header, body) = split(&ask);
    assert_eq!(header, "🐦 Wren", "{ask}");
    assert!(body.starts_with("Wren wants to: ") && body.contains("club.md") && body.ends_with("Allow it?"), "{body}");
    assert_eq!(ask["sender"], json!({"name": "Wren", "glyph": "🐦"}));
    assert!(ask.get("routine").is_none(), "a companion's work isn't a routine's run: {ask}");
    assert_eq!(labels(&ask), ["✅ Allow", "❌ Deny", "🔓 Always for Wren"]);
    let allow = button(&ask, "✅ Allow");
    tap(&phone, &button(&ask, "🔓 Always for Wren"));
    let ack = phone.next(&mut seen);
    assert!(split(&ack).1.contains("for Wren from now on without asking"), "{ack}");
    let work = ask["chat"].as_str().unwrap().to_owned();
    assert_ne!(work, home, "its own work is in a work chat");
    let items = w.companions_until(|items| {
        items[0].companion.grants == ["write_file"] && items[0].state.wakes_today == 1 && items[0].state.status == CompanionStatus::Idle
    });
    assert_eq!(items[0].companion.grants, ["write_file"]);
    let store = w.store();
    assert!(
        !store.is_allowed(&work, "write_file").unwrap() && !store.is_allowed(&home, "write_file").unwrap(),
        "no stored grant: the user's chats don't get it"
    );

    // Must-confirm (making a routine): Allow and Deny in its own words, never Always.
    w.model.calls("create_routine", json!({"name": "Mail", "instructions": "Read the club mail."}));
    w.model.says("Asked.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let ask = phone.next(&mut seen);
    let (_, body) = split(&ask);
    assert!(body.ends_with("This always needs you to say yes."), "{body}");
    let l = labels(&ask);
    assert_eq!(l.len(), 2, "{l:?}");
    assert!(l.iter().all(|x| !x.contains("Always")), "never Always for a must-confirm step: {l:?}");
    tap(&phone, ask["buttons"][1]["id"].as_str().unwrap());
    assert!(split(&phone.next(&mut seen)).1.starts_with("Denied: "));
    w.companions_until(|items| items[0].state.wakes_today == 2 && items[0].state.status == CompanionStatus::Idle);

    // The first approval's Allow, long answered: that request is over.
    tap(&phone, &allow);
    assert!(phone.next(&mut seen)["text"].as_str().unwrap().starts_with("That request already ended"));
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// Thirty ordinary texts in an hour (the hourly cap) don't block an approval: approvals have a
/// budget of their own.
#[test]
fn a_busy_hour_of_texts_does_not_block_an_approval() {
    assert_eq!((HOURLY_CAP, APPROVAL_HOURLY_CAP), (30, 30));
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    let names = ["Ash", "Birch", "Cedar"];
    for name in names {
        w.add_companion(companion(name, "", true));
    }
    w.add_companion(companion("Dove", "🕊", true));
    // Three companions text ten times each: the hour is full.
    for (i, name) in names.iter().enumerate() {
        let mut calls = Answer::call("text_me", json!({"text": format!("{name} 1")}));
        for n in 2..=DAILY_CAP {
            calls = calls.and("text_me", json!({"text": format!("{name} {n}")}));
        }
        w.model.answers(move |_| calls);
        w.model.says("Texted.");
        w.wake_through(&name.to_lowercase(), 1);
        for _ in 0..DAILY_CAP {
            let m = phone.next(&mut seen);
            assert!(m["text"].as_str().unwrap().contains(name), "{i}: {m}");
        }
    }
    // The 31st ordinary text isn't sent; the approval after it is.
    w.model.calls("text_me", json!({"text": "one more"}));
    w.model.answers(|r| {
        assert!(r.last_result().contains("already sent 30 messages"), "{}", r.last_result());
        Answer::call("write_file", json!({"path": "nest.md", "content": "twigs"}))
    });
    w.model.says("Saved.");
    w.tell(ClientMsg::WakeCompanion { id: "dove".into(), text: String::new() });
    let ask = phone.next(&mut seen);
    assert_eq!(split(&ask).0, "🕊 Dove");
    assert_eq!(labels(&ask), ["✅ Allow", "❌ Deny", "🔓 Always for Dove"]);
    tap(&phone, &button(&ask, "✅ Allow"));
    w.companions_until(|items| items.iter().any(|v| v.companion.id == "dove" && v.state.wakes_today == 1 && v.state.status == CompanionStatus::Idle));
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// `@wren hi` and `/to wren hi` are turns of yours in Wren's home chat (its persona, nothing
/// about working alone), and the answer comes back under Wren's header. With one companion
/// on the phone, a message that isn't for anyone goes to it.
#[test]
fn at_name_and_to_talk_to_a_companion_in_its_home_chat() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    let v = w.add_companion(wren());
    let home = v.companion.home.clone().unwrap();
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        let last = r.user_texts().last().cloned().unwrap();
        assert!(last.contains("from their phone") && last.ends_with("hi"), "{last}");
        assert!(!last.contains("working on your own"), "a turn of yours, not its own work: {last}");
        Answer::text("Hello from the garden.")
    });
    phone.text(ME, "@wren hi", None);
    let answer = phone.next(&mut seen);
    assert_eq!(split(&answer), ("🐦 Wren".to_owned(), "Hello from the garden.".to_owned()));
    assert_eq!(answer["chat"], home.as_str());
    w.settle();

    w.model.answers(|r| {
        assert_eq!(r.user_texts().len(), 2, "the same chat");
        assert!(r.system().contains("## You are Wren"));
        Answer::text("Still here.")
    });
    phone.text(ME, "/to WREN hi", None);
    let answer = phone.next(&mut seen);
    assert_eq!((split(&answer).1.as_str(), answer["chat"].as_str()), ("Still here.", Some(home.as_str())));
    w.settle();
    let entries = w.store().messages(&home).unwrap();
    assert_eq!(entries.last().unwrap().actor.as_deref(), Some("wren"));

    // The only companion on the phone: a message for nobody in particular is for it.
    w.model.answers(|r| {
        assert_eq!(r.user_texts().len(), 3);
        Answer::text("The shed is in May.")
    });
    phone.text(ME, "when is the shed?", None);
    let answer = phone.next(&mut seen);
    assert_eq!((split(&answer).1.as_str(), answer["chat"].as_str()), ("The shed is in May.", Some(home.as_str())));
    w.settle();

    phone.text(ME, "/to nobody hello", None);
    assert!(phone.next(&mut seen)["text"].as_str().unwrap().starts_with("There's no companion called \"nobody\""));
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// Two companions on the phone: a message for nobody in particular gets a picker (each, and
/// a new chat); a tap sends it there. `/companions` lists them all; a tap picks up its chat.
#[test]
fn a_message_for_nobody_with_two_companions_gets_a_picker() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    w.add_companion(wren());
    let robin = w.add_companion(companion("Robin", "", true));
    let finch = w.add_companion(companion("Finch", "F", false));
    phone.text(ME, "what's new?", None);
    let pick = phone.next(&mut seen);
    assert!(pick["text"].as_str().unwrap().starts_with("Who is that for?"), "{pick}");
    assert_eq!(labels(&pick), ["🐦 Wren", "✨ Robin", "💬 New chat"], "the ones on the phone, and a new chat");
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Robin"), "{}", r.system());
        assert!(r.user_texts().last().unwrap().ends_with("what's new?"));
        Answer::text("Nothing yet.")
    });
    tap(&phone, &button(&pick, "✨ Robin"));
    let answer = phone.next(&mut seen);
    assert_eq!(split(&answer), ("✨ Robin".to_owned(), "Nothing yet.".to_owned()));
    assert_eq!(answer["chat"].as_str(), robin.companion.home.as_deref());
    w.settle();
    // Sent once: the same button again says the request is over.
    tap(&phone, &button(&pick, "✨ Robin"));
    assert!(phone.next(&mut seen)["text"].as_str().unwrap().starts_with("That request already ended"));

    // A new chat instead.
    phone.text(ME, "plan a trip", None);
    let pick = phone.next(&mut seen);
    w.model.answers(|r| {
        assert!(!r.system().contains("## You are"), "an ordinary chat: {}", r.system());
        Answer::text("Where to?")
    });
    tap(&phone, &button(&pick, "💬 New chat"));
    let answer = phone.next(&mut seen);
    let (header, body) = split(&answer);
    assert!(header.starts_with("💬 ") && body == "Where to?", "{answer}");
    w.settle();

    phone.text(ME, "/companions", None);
    let list = phone.next(&mut seen);
    assert_eq!(labels(&list), ["🐦 Wren", "✨ Robin", "F Finch"], "every companion");
    tap(&phone, &button(&list, "F Finch"));
    let resumed = phone.next(&mut seen);
    assert_eq!(resumed["chat"].as_str(), finch.companion.home.as_deref());
    assert_eq!(split(&resumed), ("F Finch".to_owned(), "Nothing answered here yet. Reply to this message to continue.".to_owned()));
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// Telegram shows at most 8 buttons on a message: with more companions than fit, the picker
/// keeps "New chat" and says how to reach the rest, and `/companions` shows the first 8.
#[test]
fn a_picker_fits_on_one_message() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let names = ["Ash", "Birch", "Cedar", "Dove", "Elm", "Fern", "Gorse", "Hazel", "Ivy"];
    for name in names {
        w.add_companion(companion(name, "", true));
    }
    let mut seen = phone.count();
    phone.text(ME, "hello?", None);
    let pick = phone.next(&mut seen);
    let l = labels(&pick);
    assert_eq!(l.len(), 8, "{l:?}");
    assert_eq!(l.last().map(String::as_str), Some("💬 New chat"));
    assert!(pick["text"].as_str().unwrap().contains("2 more aren't shown: send @name"), "{pick}");
    phone.text(ME, "/companions", None);
    let list = phone.next(&mut seen);
    assert_eq!(labels(&list).len(), 8);
    assert!(list["text"].as_str().unwrap().contains("1 more aren't shown"), "{list}");
}

/// A message while its chat is working steers the reply: it gets it at its next step (no turn
/// of its own), and the answer comes back to the phone.
#[test]
fn a_reply_while_it_works_steers_it() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    w.add_companion(wren());
    let (started_tx, started) = std::sync::mpsc::channel();
    let (go, go_rx) = std::sync::mpsc::channel::<()>();
    w.model.answers(move |_| {
        started_tx.send(()).unwrap();
        go_rx.recv().unwrap();
        Answer::call("write_file", json!({"path": "shed.md", "content": "shed"}))
    });
    w.model.answers(|r| {
        let users = r.user_texts();
        assert!(users.last().unwrap().contains("and the roof too"), "the steering message is in this request: {users:?}");
        Answer::text("Shed and roof noted.")
    });
    phone.text(ME, "@wren note the shed", None);
    started.recv_timeout(PATIENCE).unwrap();
    phone.text(ME, "and the roof too", Some("m-unknown"));
    let note = phone.next(&mut seen);
    assert_eq!(split(&note), ("🐦 Wren".to_owned(), "Wren is still working on that; your message reaches it at its next step.".to_owned()));
    go.send(()).unwrap();
    let answer = phone.next(&mut seen);
    assert_eq!(split(&answer).1, "Shed and roof noted.");
    w.settle();
    assert_eq!(phone.count(), seen, "one answer: no turn of its own");
    assert_eq!(w.model.unused(), 0);
    w.model.check();
}

/// A digest texted to the phone carries 👍 / 👎; a tap is feedback on the digest (the learning
/// seam answers; until learning is in, it says it isn't available yet).
#[test]
fn thumbs_on_a_texted_digest_are_feedback() {
    let time = Time::new("2026-11-24 09:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    w.add_companion(wren());
    w.model.calls("report", json!({"title": "Club work day Sat 9:00", "body": "RSVP sent."}));
    w.model.says("Reported.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let digest = phone.next(&mut seen);
    let (header, body) = split(&digest);
    assert_eq!(header, "🐦 Wren");
    assert!(body.starts_with("Club work day Sat 9:00\n\nRSVP sent.") && body.ends_with("(Reply to this message to talk to Wren about it.)"), "{body}");
    assert_eq!(labels(&digest), ["👍", "👎"]);
    tap(&phone, &button(&digest, "👎"));
    let ack = phone.next(&mut seen);
    let said = split(&ack).1;
    if said.starts_with("Noted 👎") {
        // Learning is in: a reply to the thanks says why.
        phone.text(ME, "skip the book sales", Some(&format!("m{seen}")));
        assert!(split(&phone.next(&mut seen)).1.starts_with("Thanks"));
    } else {
        assert!(said.starts_with("Couldn't note that: feedback on companions isn't available yet"), "{ack}");
    }
    assert_eq!(w.model.unused(), 0);
}

/// In its quiet hours a companion's texts wait (its digest, `text_me`) and go out together when
/// they end; its approvals don't wait.
#[test]
fn quiet_hours_hold_texts_but_not_approvals() {
    let time = Time::new("2026-11-24 23:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    w.add_companion(Companion { quiet: Some(Quiet { from: "22:00".into(), to: "07:00".into(), zone: Some("UTC".into()) }), ..wren() });
    w.model.calls("write_file", json!({"path": "late.md", "content": "x"}));
    w.model.answers(|_| Answer::call("text_me", json!({"text": "The frost came early."})));
    w.model.answers(|r| {
        assert!(r.last_result().contains("quiet hours"), "{}", r.last_result());
        Answer::call("report", json!({"title": "Frost tonight", "body": "Covered the beds."}))
    });
    w.model.says("Reported.");
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let ask = phone.next(&mut seen);
    assert!(split(&ask).1.starts_with("Wren wants to: "), "an approval goes in quiet hours: {ask}");
    tap(&phone, &button(&ask, "✅ Allow"));
    phone.next(&mut seen);
    w.companions_until(|items| {
        items[0].state.wakes_today == 1 && items[0].state.status != CompanionStatus::Working && items[0].state.status != CompanionStatus::Waiting
    });
    w.settle();
    assert_eq!(phone.count(), seen, "nothing else at night");
    time.set("2026-11-25 07:01");
    let batch = phone.next(&mut seen);
    let (header, body) = split(&batch);
    assert_eq!(header, "🐦 Wren");
    assert!(body.starts_with("2 more from Wren, held back during its quiet hours") && body.contains("• The frost came early.\n• Frost tonight"), "{body}");
    assert_eq!(w.model.unused(), 0);
}

/// A watch (a routine Wren owns) whose Tell me includes Text me reports once on the phone, not
/// once for the routine and again for Wren: the watch's own Tell me texts its report (an
/// urgent one; the others wait for Wren's check-in digest).
#[test]
fn a_watchs_report_is_texted_once() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    let v = w.add_companion(wren());
    // Before its 8:00 check-in.
    let r = w.save(Routine {
        channels: vec![CHANNEL_DESKTOP.into(), CHANNEL_PHONE.into()],
        companion: Some(v.companion.id.clone()),
        ..daily("Club mail", "07:30")
    });
    assert_eq!(r.companion.as_deref(), Some("wren"), "a watch of Wren's");
    w.model.calls("report", json!({"title": "Work day Sat", "body": "At the shed.", "urgent": true}));
    w.model.says("Reported.");
    time.set("2026-11-24 07:30");
    let text = phone.next(&mut seen);
    assert!(text["text"].as_str().unwrap().contains("Work day Sat"), "{text}");
    w.finished(&r.id);
    w.settle();
    let after: Vec<Value> = phone.sent.lock().unwrap().iter().skip(seen).cloned().collect();
    assert!(after.is_empty(), "texted once, not again for Wren: {after:?}");
    assert_eq!(w.model.unused(), 0);
}

/// A channels.json from before companions (routines by their bare id) still works: a reply to
/// a routine's text sent then continues its run's chat.
#[test]
fn an_old_channels_file_with_routine_keys_loads() {
    let time = Time::new("2026-11-24 07:00");
    let (mut w, phone) = world(&time);
    w.pair(&phone);
    let mut seen = phone.count();
    let r = w.save(Routine { channels: vec![CHANNEL_DESKTOP.into(), CHANNEL_PHONE.into()], ..daily("Loom deals", "08:00") });
    w.model.calls("report", json!({"title": "A loom", "body": "Cheap."}));
    w.model.says("Reported.");
    time.set("2026-11-24 08:00");
    let text = phone.next(&mut seen);
    let chat = text["chat"].as_str().unwrap().to_owned();
    w.finished(&r.id);
    w.settle();
    // As a byob before companions wrote it.
    let path = w.home.path().join("channels.json");
    let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    for d in file["recent"].as_array_mut().unwrap() {
        if let Some(s) = d.as_object_mut().unwrap().remove("source") {
            d["routine"] = json!(s.as_str().unwrap().strip_prefix("routine:").unwrap());
        }
    }
    file["sent"] = json!({ r.id.clone(): [1] });
    std::fs::write(&path, file.to_string()).unwrap();
    assert!(std::fs::read_to_string(&path).unwrap().contains(&format!("\"routine\":\"{}\"", r.id)));
    w.restart();
    w.wait(|m| match m {
        ServerMsg::Phone(s) if s.phone.is_some() && s.channels.iter().any(|c| c.key == KEY && c.ok) => Some(()),
        _ => None,
    });
    w.model.says("The Woolery.");
    phone.text(ME, "Which shop?", Some(&format!("m{seen}")));
    let answer = phone.next(&mut seen);
    assert_eq!(answer["chat"], chat.as_str(), "the run's chat, from the old file's routine key");
    assert_eq!(split(&answer), ("🔁 Loom deals".to_owned(), "The Woolery.".to_owned()));
    w.settle();
    let saved = std::fs::read_to_string(&path).unwrap();
    assert!(saved.contains(&format!("\"source\": \"routine:{}\"", r.id)), "written back with sources: {saved}");
    w.model.check();
}
