//! Rooms, end to end: a room has a chat of its own; a message there is answered by the
//! companion it @mentions (then the next one mentioned, in a turn of its own), else by the
//! lead; each companion reads the others' replies as theirs; replies keep who said them after
//! a restart. Hand-offs: a companion hands a task to another, which works on it alone (a
//! write waits for the user), and its result comes back into the room as its message; chains
//! stop at depth 3, a chat hands off at most 10 tasks an hour, and nobody hands to itself.

use byob_protocol::companions::{Companion, CompanionEventKind, Room, RoomView};
use byob_protocol::{ApprovalAnswer, EntryRole};

use std::collections::BTreeMap;

use super::routines::Time;
use super::*;

/// Save a companion as a client would; its id.
fn companion(w: &mut World, name: &str, about: &str) -> String {
    let c = Companion { name: name.into(), about: about.into(), quiet: None, ..Companion::default() };
    w.tell(ClientMsg::SaveCompanion { companion: c });
    w.wait(|m| match m {
        ServerMsg::Companions { items, .. } => items.iter().find(|v| v.companion.name == name && v.companion.home.is_some()).map(|v| v.companion.id.clone()),
        _ => None,
    })
}

/// Save a room as a client would; its view once it has its chat.
fn save_room(w: &mut World, room: Room) -> RoomView {
    let name = room.name.clone();
    w.tell(ClientMsg::SaveRoom { room });
    w.wait(|m| match m {
        ServerMsg::Companions { rooms, .. } => rooms.iter().find(|r| r.room.name == name && r.room.chat.is_some()).cloned(),
        _ => None,
    })
}

/// Ada (the lead) and Wren in the room Garden, its chat open.
fn garden() -> (World, String) {
    let mut w = World::new();
    let ada = companion(&mut w, "Ada", "You plan the garden work.\nYou like lists.");
    let wren = companion(&mut w, "Wren", "You keep an eye on the club mail.");
    let room = save_room(&mut w, Room { name: "Garden".into(), members: vec![wren, ada.clone()], lead: Some(ada), ..Room::default() });
    let chat = room.room.chat.clone().unwrap();
    w.open_chat(&chat);
    (w, chat)
}

/// The next reply in the chat in view (its entry once finished).
fn next_reply(w: &mut World) -> Entry {
    let mut reply = None;
    let id = w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.role == EntryRole::Assistant && reply.is_none() => {
            reply = Some(e.id);
            None
        }
        ServerMsg::EntryFinished { id, .. } if Some(*id) == reply => Some(*id),
        _ => None,
    });
    w.seen.entries.iter().find(|e| e.id == id).cloned().unwrap()
}

/// The roles of a request's messages alternate (after the system prompt).
fn alternates(r: &Request) -> bool {
    let roles: Vec<&str> = r.messages().iter().skip(1).filter_map(|m| m["role"].as_str()).filter(|r| *r != "tool").collect();
    roles.windows(2).all(|w| w[0] != w[1])
}

/// SaveRoom makes the room's chat; a message with no mention is the lead's; "@wren and @ada"
/// is Wren's, then Ada's in a turn of her own with no new message from the user; each reads
/// the other's replies as user messages "[Name]: …"; after a restart the replies are still
/// theirs.
#[test]
fn a_room_answers_by_mention_or_lead_and_each_reads_the_others() {
    let (mut w, chat) = garden();
    let row = w.store().chat(&chat).unwrap().unwrap();
    assert_eq!((row.origin.as_deref(), row.title.as_str()), (Some("room:garden"), "Garden"));

    w.model.answers(|r| {
        assert!(r.system().contains("## You are Ada"), "{}", r.system());
        assert!(r.system().contains("You're in the room Garden with Wren - You keep an eye on the club mail. and the user"), "{}", r.system());
        assert!(r.tools().contains(&"hand_off".to_owned()), "{:?}", r.tools());
        Answer::text("Ada here: the beds need weeding.")
    });
    let first = w.send("Who's around?");
    assert_eq!(first.reply.actor.as_deref(), Some("ada"), "no mention: the lead answers");

    w.model.answers(|r| {
        assert!(r.system().contains("## You are Wren"), "{}", r.system());
        let users = r.user_texts().join("\n---\n");
        assert!(users.contains("[Ada]: Ada here: the beds need weeding."), "{users}");
        assert!(!r.assistant_texts().iter().any(|t| t.contains("beds need weeding")), "Ada's reply isn't Wren's: {:?}", r.assistant_texts());
        assert!(alternates(r), "{:?}", r.messages());
        Answer::text("The club meets Saturday.")
    });
    w.model.answers(|r| {
        assert!(r.system().contains("## You are Ada"), "{}", r.system());
        let last = r.user_texts().pop().unwrap_or_default();
        assert!(last.contains("[Wren]: The club meets Saturday."), "{last}");
        assert!(last.contains("It's your turn, Ada"), "{last}");
        assert!(r.assistant_texts().iter().any(|t| t.contains("beds need weeding")), "her own reply stays hers");
        assert!(alternates(r), "{:?}", r.messages());
        Answer::text("Then we weed on Friday.")
    });
    let wren = w.send("@wren and @ada what's on this week?");
    assert_eq!(wren.reply.actor.as_deref(), Some("wren"), "the first mentioned answers first");
    let ada = next_reply(&mut w);
    assert_eq!((ada.actor.as_deref(), ada.content.as_str()), (Some("ada"), "Then we weed on Friday."));
    w.model.check();
    let users = w.seen.entries.iter().filter(|e| e.role == EntryRole::User).count();
    assert_eq!(users, 2, "Ada's turn added no message of the user's");

    w.restart();
    w.open_chat(&chat);
    let actors: Vec<Option<&str>> = w.seen.entries.iter().map(|e| e.actor.as_deref()).collect();
    assert_eq!(actors, [None, Some("ada"), None, Some("wren"), Some("ada")]);
    assert_eq!(w.model.unused(), 0);
}

/// Regression: deleting a room kept its chat as an ordinary chat, so the room didn't go away.
/// Now it goes for good with its chat; a room whose last member is deleted goes too.
#[test]
fn deleting_a_room_deletes_its_chat_and_a_room_goes_with_its_last_member() {
    let (mut w, chat) = garden();
    w.tell(ClientMsg::DeleteRoom { id: "garden".into() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == chat).then_some(()));
    w.wait(|m| matches!(m, ServerMsg::Companions { rooms, .. } if rooms.is_empty()).then_some(()));
    assert!(w.store().chat(&chat).unwrap().is_none());
    let mail = save_room(&mut w, Room { name: "Mail".into(), members: vec!["wren".into()], ..Room::default() });
    let mail_chat = mail.room.chat.clone().unwrap();
    w.tell(ClientMsg::DeleteCompanion { id: "wren".into(), keep_chats: true, forget: false });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == mail_chat).then_some(()));
    w.wait(|m| matches!(m, ServerMsg::Companions { rooms, .. } if rooms.is_empty()).then_some(()));
    assert!(w.store().chat(&mail_chat).unwrap().is_none());
}

/// Regression: in a room a companion's turn used the room chat's model, not its own. Plugins
/// hear which companion an event in a room is about.
#[test]
fn in_a_room_each_companion_speaks_with_its_own_model() {
    let mut w = World::with(|c| {
        let p =
            byob_types::profile::Profile { name: "Small".into(), base_url: c.inference.base_url.clone(), model: "small-model".into(), ..Default::default() };
        c.profiles.insert("small".into(), p);
    });
    let ada = companion(&mut w, "Ada", "You plan the garden work.");
    let c = Companion { name: "Wren".into(), about: "You read the mail.".into(), model: Some("small".into()), quiet: None, ..Companion::default() };
    w.tell(ClientMsg::SaveCompanion { companion: c });
    let wren = w.wait(|m| match m {
        ServerMsg::Companions { items, .. } => items.iter().find(|v| v.companion.name == "Wren" && v.companion.home.is_some()).map(|v| v.companion.id.clone()),
        _ => None,
    });
    let room = save_room(&mut w, Room { name: "Garden".into(), members: vec![wren, ada.clone()], lead: Some(ada), ..Room::default() });
    let chat = room.room.chat.clone().unwrap();
    w.open_chat(&chat);
    w.model.answers(|r| {
        assert_eq!(who(r), "Wren");
        assert_eq!(r.0["model"], "small-model");
        Answer::text("Wren here.")
    });
    let wren_turn = w.send("@wren hi");
    w.model.answers(|r| {
        assert_eq!(who(r), "Ada");
        assert_ne!(r.0["model"], "small-model");
        Answer::text("Ada here.")
    });
    w.send("hi all");
    w.model.check();
    let (c, entry) = (chat.clone(), wren_turn.reply.id);
    let about = w.engine.probe(move |e| e.actor_of_event(&c, &json!({"entry": entry})));
    assert_eq!(about.as_deref(), Some("wren"));
}

/// Regression: in a room a companion could hand a task to any companion, even one not in the
/// room. Now only to its other members.
#[test]
fn in_a_room_hand_offs_go_only_to_its_members() {
    let (mut w, _chat) = garden();
    companion(&mut w, "Finch", "You shop.");
    w.model.calls("hand_off", json!({"to": "Finch", "task": "Buy seeds."}));
    w.model.answers(|r| Answer::text(format!("Ada: {}", r.last_result())));
    let turn = w.send("Have Finch buy seeds.");
    let result = turn.result("hand_off");
    assert!(result.contains("called \"Finch\" in this room") && result.contains("Wren"), "{result}");
    assert_eq!(w.model.unused(), 0);
}

/// Regression: a handed task ran under the taker's own rules (and its "Always" grants), so a
/// companion that may only read could have one that may edit do the writing. Now it works
/// under the stricter of the two; a card nobody answers in 12 hours is denied and the result
/// still comes back into the room, without a "nothing new" in the taker's activity.
#[test]
fn a_handed_task_keeps_to_the_stricter_rules_and_comes_back_when_nobody_answers() {
    let time = Time::new("2026-11-24 07:00");
    let mut w = time.world();
    let ada = companion(&mut w, "Ada", "You plan the garden work.");
    let wren = companion(&mut w, "Wren", "You keep an eye on the club mail.");
    for id in [&ada, &wren] {
        w.tell(ClientMsg::SetRoutineEnabled { id: crate::companions::schedule::check_in_id(id), enabled: false });
    }
    // Wren may edit on its own, and was given write_file for good.
    let mut c = w.companions_now().into_iter().find(|v| v.companion.id == wren).unwrap().companion;
    c.unattended = byob_types::config::Approvals::AllowEdits;
    c.grants = vec!["write_file".into()];
    w.tell(ClientMsg::SaveCompanion { companion: c });
    w.companions_where(|items| items.iter().any(|v| v.companion.grants.len() == 1));
    let room = save_room(&mut w, Room { name: "Garden".into(), members: vec![wren.clone(), ada.clone()], lead: Some(ada), ..Room::default() });
    let chat = room.room.chat.clone().unwrap();
    w.open_chat(&chat);
    for _ in 0..4 {
        w.model.answers(|r| match (who(r), r.tool_results().is_empty()) {
            ("Ada", true) => Answer::call("hand_off", json!({"to": "wren", "task": "Write down the shed date."})),
            ("Ada", false) => Answer::text("Handed."),
            ("Wren", true) => Answer::call("write_file", json!({"path": "shed.md", "content": "May"})),
            ("Wren", false) => {
                assert!(r.last_result().contains(crate::companions::wake::NOBODY_ANSWERED), "{}", r.last_result());
                Answer::text("Couldn't write it down: nobody allowed it.")
            }
            (other, _) => panic!("unexpected request from {other}"),
        });
    }
    w.tell(ClientMsg::SendMessage { text: "Have Wren note the shed date.".into(), attachments: vec![] });
    // Ada may only read on her own: Wren's write waits for the user.
    w.wait(|m| match m {
        ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::Waiting, .. } if *companion == wren => Some(()),
        _ => None,
    });
    time.set("2026-11-24 19:01");
    let posted = w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.actor.as_deref() == Some(wren.as_str()) && e.content.contains("Couldn't write it down") => Some(e.clone()),
        _ => None,
    });
    assert!(posted.content.starts_with("**Wren finished: Write down the shed date.**"), "{}", posted.content);
    assert_eq!(w.store().messages(&chat).unwrap().last().unwrap().actor.as_deref(), Some(wren.as_str()), "posted in the room");
    w.model.check();
    let items = w.activity(&wren);
    assert!(!items.iter().any(|i| i.kind == "quiet"), "its result went back to the room: not \"nothing new\": {items:?}");
    assert_eq!(w.model.unused(), 0);
}

/// Regression: a handed task's card offered "Always for Wren", which gave Wren the tool for its
/// own work and did nothing for the task (its grants don't count there). Now the card offers
/// no "Always", and an "Always" answer (an old client's) allows it once.
#[test]
fn a_handed_tasks_card_offers_no_always() {
    let (mut w, _chat) = garden();
    let wren = "wren".to_owned();
    let mut c = w.companions_now().into_iter().find(|v| v.companion.id == wren).unwrap().companion;
    c.unattended = byob_types::config::Approvals::AllowEdits;
    w.tell(ClientMsg::SaveCompanion { companion: c });
    w.companions_where(|items| items.iter().any(|v| v.companion.unattended == byob_types::config::Approvals::AllowEdits));
    for _ in 0..4 {
        w.model.answers(|r| match (who(r), r.tool_results().is_empty()) {
            ("Ada", true) => Answer::call("hand_off", json!({"to": "wren", "task": "Write down the shed date."})),
            ("Ada", false) => Answer::text("Handed."),
            ("Wren", true) => Answer::call("write_file", json!({"path": "shed.md", "content": "May"})),
            ("Wren", false) => Answer::text("Wrote it down."),
            (other, _) => panic!("unexpected request from {other}"),
        });
    }
    w.tell(ClientMsg::SendMessage { text: "Have Wren note the shed date.".into(), attachments: vec![] });
    let step = w.wait(|m| match m {
        ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::Waiting, step, .. } if *companion == wren => *step,
        _ => None,
    });
    let always_for = w.engine.probe(move |e| e.pending.get(&step).map(|p| (p.step.always_for.clone(), p.step.always_offered())));
    assert_eq!(always_for, Some((Some(String::new()), false)));
    w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Always });
    w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.actor.as_deref() == Some("wren") && e.content.contains("Wrote it down") => Some(()),
        _ => None,
    });
    w.model.check();
    let grants = w.companions_now().into_iter().find(|v| v.companion.id == wren).map(|v| v.companion.grants);
    assert_eq!(grants, Some(vec![]), "nothing granted for good");
    assert_eq!(w.model.unused(), 0);
}

/// Regression: with the companions plugin off, `hand_off` was still offered in a companion's
/// turn (the face goes with the plugin, like `update_goal`).
#[test]
fn with_the_plugin_off_there_is_no_hand_off() {
    let (mut w, chat) = garden();
    w.tell(ClientMsg::SetPluginEnabled { scope: byob_protocol::ConfigScope::Global, plugin: "companions".into(), enabled: Some(false) });
    w.wait(|m| match m {
        ServerMsg::Extensions(e) => e.plugins.iter().any(|p| p.id == "companions" && !p.enabled).then_some(()),
        _ => None,
    });
    w.open_chat(&chat);
    w.model.answers(|r| {
        for t in ["hand_off", "update_goal"] {
            assert!(!r.tools().contains(&t.to_owned()), "{t}: {:?}", r.tools());
        }
        Answer::text("Hi.")
    });
    let turn = w.send("hello");
    assert_eq!(turn.reply.actor.as_deref(), Some("ada"), "still the room's");
    w.model.check();
}

/// Who's asking in a hand-off story, by the persona in the request.
fn who(r: &Request) -> &'static str {
    ["Ada", "Wren", "Robin", "Finch"].into_iter().find(|n| r.system().contains(&format!("## You are {n}\n"))).unwrap_or("?")
}

/// Ada hands Wren a task from the room: Wren wakes in a work chat of its own, unattended (its
/// write waits for the user); once allowed and done, its result is posted back into the room
/// as Wren's message, and clients hear it was handed off.
#[test]
fn a_hand_off_wakes_the_other_and_its_result_comes_back_into_the_room() {
    let (mut w, chat) = garden();
    // Ada's next request and Wren's first come in either order: one script answers both.
    for _ in 0..4 {
        w.model.answers(|r| match (who(r), r.tool_results().is_empty()) {
            ("Ada", true) => Answer::call("hand_off", json!({"to": "wren", "task": "Write down that the shed is in May."})),
            ("Ada", false) => Answer::text(format!("Done: {}", r.last_result())),
            ("Wren", true) => {
                let users = r.user_texts().join("\n");
                assert!(users.contains("Task from Ada:\n\n```\nWrite down that the shed is in May.\n```"), "{users}");
                assert!(users.contains("working on your own") && users.contains("Ada handed you a task"), "{users}");
                Answer::call("write_file", json!({"path": "shed.md", "content": "May"}))
            }
            ("Wren", false) => Answer::text("Noted: the shed is in May."),
            (other, _) => panic!("unexpected request from {other}"),
        });
    }
    w.tell(ClientMsg::SendMessage { text: "Have Wren note the shed date.".into(), attachments: vec![] });
    let (mut reply, mut ada_done, mut waiting) = (None, false, None);
    w.wait(|m| {
        match m {
            ServerMsg::EntryAdded(e) if e.role == EntryRole::Assistant && reply.is_none() => reply = Some(e.id),
            ServerMsg::EntryFinished { id, .. } if Some(*id) == reply => ada_done = true,
            ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::Waiting, chat, step, .. } if companion == "wren" => {
                waiting = Some((chat.clone().unwrap(), step.unwrap()));
            }
            _ => {}
        }
        (ada_done && waiting.is_some()).then_some(())
    });
    w.model.check();
    let ada = w.seen.entries.iter().find(|e| Some(e.id) == reply).cloned().unwrap();
    assert_eq!(ada.actor.as_deref(), Some("ada"));
    assert!(ada.content.contains("Handed to Wren; the result will be posted here."), "{}", ada.content);
    let (work, step) = waiting.unwrap();
    let row = w.store().chat(&work).unwrap().unwrap();
    assert_eq!(row.origin.as_deref(), Some("companion:wren"));
    assert!(row.title.starts_with("Wren · Hand-off · "), "{}", row.title);

    w.tell(ClientMsg::Approve { step, answer: ApprovalAnswer::Allow });
    let posted = w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.actor.as_deref() == Some("wren") => Some(e.clone()),
        _ => None,
    });
    assert!(posted.content.starts_with("**Wren finished: Write down that the shed is in May.**"), "{}", posted.content);
    assert!(posted.content.contains("Noted: the shed is in May."), "{}", posted.content);
    assert_eq!(byob_protocol::companions::update_link(&posted.content), Some(work.as_str()));
    let (companion, at, title) = w.wait(|m| match m {
        ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::HandedOff, chat, title, .. } => Some((companion.clone(), chat.clone(), title.clone())),
        _ => None,
    });
    assert_eq!((companion.as_str(), at.as_deref(), title.as_str()), ("wren", Some(chat.as_str()), "Wren finished: Write down that the shed is in May."));
    assert!(row.workspace.join("shed.md").exists(), "Wren wrote it on its own computer");
    let saved = w.store().messages(&chat).unwrap();
    assert_eq!(saved.last().unwrap().actor.as_deref(), Some("wren"), "the result is Wren's in the room");
    assert_eq!(w.model.unused(), 0);
}

/// Regression: a hand-off whose wake waited for Wren (busy with a check-in) and was dropped
/// when Wren was paused never answered: Ada had said the result would be posted, and nothing
/// came. Now the room hears Wren didn't get to it.
#[test]
fn a_hand_off_that_never_runs_says_so_in_the_room() {
    let (mut w, chat) = garden();
    // Wren's check-in waits for the user with a write.
    w.model.answers(|r| {
        assert_eq!(who(r), "Wren");
        Answer::call("write_file", json!({"path": "x.md", "content": "x"}))
    });
    w.tell(ClientMsg::WakeCompanion { id: "wren".into(), text: String::new() });
    let step = w.wait(|m| match m {
        ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::Waiting, step, .. } if companion == "wren" => *step,
        _ => None,
    });
    w.open_chat(&chat);
    w.model.answers(|r| {
        assert_eq!(who(r), "Ada");
        Answer::call("hand_off", json!({"to": "Wren", "task": "Count the seed packets."}))
    });
    w.model.answers(|r| Answer::text(format!("Ada: {}", r.last_result())));
    let ada = w.send("Have Wren count the seeds.");
    assert!(ada.reply.content.contains("Handed to Wren (it starts as soon as it's free)"), "{}", ada.reply.content);
    w.model.check();

    w.tell(ClientMsg::SetCompanionAwake { id: "wren".into(), awake: false });
    let posted = w.wait(|m| match m {
        ServerMsg::EntryAdded(e) if e.content.contains("didn't get to it") => Some(e.clone()),
        _ => None,
    });
    assert!(posted.content.starts_with("**Wren didn't get to it: Count the seed packets.**"), "{}", posted.content);
    assert!(posted.content.contains("Wren is paused"), "{}", posted.content);
    assert_eq!(posted.actor.as_deref(), Some("wren"));
    assert_eq!(w.store().messages(&chat).unwrap().last().unwrap().actor.as_deref(), Some("wren"), "posted in the room");

    // Paused, Wren's check-in stopped too: its card goes unanswered.
    w.settle();
    assert!(!w.engine.probe(move |e| e.pending.contains_key(&step)), "its card went with it");
    assert_eq!(w.model.unused(), 0);
}

/// Ada → Wren → Robin → Finch, and Finch can't hand on (depth 4); nobody hands to itself; the
/// 11th hand-off from a chat in an hour is refused.
#[test]
fn hand_offs_stop_at_depth_three_ten_an_hour_and_never_to_oneself() {
    let (mut w, chat) = garden();
    companion(&mut w, "Robin", "You fix things.");
    companion(&mut w, "Finch", "You shop.");
    let next = |n: &str| match n {
        "Ada" => "Wren",
        "Wren" => "Robin",
        "Robin" => "Finch",
        _ => "Ada",
    };
    for _ in 0..8 {
        w.model.answers(move |r| {
            let me = who(r);
            if r.tool_results().is_empty() {
                Answer::call("hand_off", json!({"to": next(me), "task": format!("Pass it on (from {me}).")}))
            } else {
                Answer::text(format!("{me}: {}", r.last_result()))
            }
        });
    }
    let ada = w.send("Start the chain.");
    ada.step("hand_off").done();
    // Every wake of the chain ends, each result going back where its task came from.
    let mut back: BTreeMap<String, (Option<String>, String)> = BTreeMap::new();
    w.wait(|m| {
        if let ServerMsg::CompanionEvent { companion, kind: CompanionEventKind::HandedOff, chat, body, .. } = m {
            back.insert(companion.clone(), (chat.clone(), body.clone()));
        }
        (back.len() == 3).then_some(())
    });
    assert_eq!(back["wren"].0.as_deref(), Some(chat.as_str()), "Wren's result came back into the room");
    assert!(back["finch"].1.contains("hand-offs go at most 3 deep"), "Finch's own hand-off was refused: {:?}", back["finch"]);
    let finch = w.model.requests().into_iter().find(|r| who(r) == "Finch" && !r.tool_results().is_empty()).unwrap();
    assert!(finch.last_result().contains("already handed on 3 times"), "{}", finch.last_result());
    w.model.check();
    assert_eq!(w.model.unused(), 0);

    // To itself, and an 11th hand-off in the hour.
    let now = w.engine.probe(|e| e.now_ms());
    let seeded = chat.clone();
    w.engine.probe(move |e| e.companions.rooms.seed_sent(&seeded, &[now; 10]));
    w.model.answers(|_| Answer::call("hand_off", json!({"to": "Ada", "task": "Do it."})).and("hand_off", json!({"to": "Wren", "task": "Do it."})));
    w.model.says("Fine, I'll do it myself.");
    w.settle();
    let turn = w.send("Once more.");
    let results = turn.results_of("hand_off");
    assert!(results[0].contains("can't hand a task to yourself"), "{}", results[0]);
    assert!(results[1].contains("already handed off 10 tasks in the last hour"), "{}", results[1]);
    assert!(turn.steps("hand_off").iter().all(|s| s.status == StepStatus::Failed));
    assert_eq!(w.model.unused(), 0);
}
