//! seitan.chat rooms end to end: two byob engines, each with a scripted model, linked
//! through one room on an in-process relay (never seitan.chat).

use std::path::Path;
use std::sync::Arc;

use byob_protocol::{ClientMsg, Connection, Entry, RoomAction, ServerMsg, Step, StepStatus, ToolAccess};
use byob_seitan::fake::FakeRelay;
use byob_store::Paths;
use byob_tools::Access;
use byob_types::InferenceConfig;
use serde_json::json;

use crate::extensions::PluginsConfig;
use crate::extensions_tests::{recv, system, turn};
use crate::loop_tests::{Reply, Requests, call, fake_llm};
use crate::natives::{Natives, bundled_plugins};
use crate::{EngineConfig, EngineHandle, LocalConnection, Policy};

fn engine(script: Vec<Reply>, home: &Path, relay: &str) -> (EngineHandle, Requests) {
    let (url, requests) = fake_llm(script, "title");
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    let ws = home.join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    config.workspace = ws;
    config.tools = byob_tools::builtin();
    config.policy = Some(Policy::ALLOW_ALL);
    config.paths = Some(Paths::at(home));
    config.auto_title = false;
    config.seitan_relay = Some(relay.to_owned());
    config.plugins = Some(PluginsConfig {
        bundled_cache: Some(home.join("bundled-plugins")),
        global_roots: vec![home.join("plugins")],
        scratch_root: Some(home.join("chats")),
        bundled: bundled_plugins(),
        natives: Natives::builtin(),
        ..Default::default()
    });
    (EngineHandle::spawn_with(config).unwrap(), requests)
}

fn hello(engine: &EngineHandle) -> LocalConnection {
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    c
}

/// The chat the client was moved into by its first message.
fn chat_of(seen: &[ServerMsg]) -> String {
    seen.iter().find_map(|m| if let ServerMsg::ChatOpened { chat: Some(s), .. } = m { Some(s.id.clone()) } else { None }).expect("a chat opened")
}

fn steps<'a>(e: &'a Entry, tool: &str) -> Vec<&'a Step> {
    e.steps.iter().filter(|s| s.tool == tool).collect()
}

/// Every file under `dir` but `except` that holds `needle`.
fn files_with(dir: &Path, needle: &str, except: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.file_name().is_some_and(|n| n != except) && std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle.as_bytes())) {
                found.push(p.display().to_string());
            }
        }
    }
    found
}

/// What the model got back from each call (the last request has every result of the turn).
fn results(reqs: &Requests) -> Vec<String> {
    let reqs = reqs.lock().unwrap();
    let last = reqs.iter().rev().find(|r| r.get("tools").is_some()).unwrap();
    last["messages"].as_array().unwrap().iter().filter(|m| m["role"] == "tool").map(|m| m["content"].as_str().unwrap_or_default().to_owned()).collect()
}

fn secret_in(home: &Path) -> String {
    let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(home.join(crate::rooms::FILE)).unwrap()).unwrap();
    let chats = saved["chats"].as_object().unwrap();
    chats.values().next().unwrap()["rooms"][0]["secret"].as_str().unwrap().to_owned()
}

#[test]
fn two_byob_chats_talk_through_a_room() {
    let relay = FakeRelay::start();
    let (home_a, home_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());

    // Alice's chat: one message, then linked from the chat menu.
    let (alice, requests_a) = engine(
        vec![
            Reply::Text("ready"),
            call("room_wait", r#"{"timeout_seconds": 20}"#),
            call("room_post", r#"{"message": "hi bob, alice here"}"#),
            Reply::Text("alice done"),
        ],
        home_a.path(),
        &relay.base,
    );
    let mut a = hello(&alice);
    let (_, seen) = turn(&mut a, "hi", |_, _| {});
    let chat_a = chat_of(&seen);
    a.send(ClientMsg::Room { chat: chat_a.clone(), action: RoomAction::Link { name: Some("alice".into()), close_password: None } });
    let invite = loop {
        if let ServerMsg::Rooms { chat, rooms } = recv(&mut a)
            && let Some(inv) = rooms.first().and_then(|r| r.invite.clone())
        {
            assert_eq!(chat, chat_a);
            assert_eq!((rooms[0].alias.as_str(), rooms[0].default), ("room", true));
            assert!(rooms[0].me.starts_with("alice#") && rooms[0].relay.starts_with("127.0.0.1:"), "{rooms:?}");
            break inv.link;
        }
    };
    assert!(invite.starts_with(&format!("{}/i#", relay.base)), "{invite}");

    // Bob's chat: he pastes the invite. His model first tries a link he never pasted.
    let unpasted = format!("https://seitan.chat/i#{}", "A".repeat(43));
    let (bob, requests_b) = engine(
        vec![
            call("room_join", &json!({"link": unpasted}).to_string()),
            call("room_join", &json!({"link": invite, "name": "bob"}).to_string()),
            call("room_post", r#"{"message": "hello from bob"}"#),
            call("room_wait", r#"{"timeout_seconds": 20}"#),
            Reply::Text("bob done"),
        ],
        home_b.path(),
        &relay.base,
    );
    let user_b = format!("join this and say hello: {invite}");
    let bob_turn = std::thread::spawn(move || {
        let mut b = hello(&bob);
        let (entry, _) = turn(&mut b, &user_b, |_, _| {});
        (entry, bob)
    });

    // Alice's model waits for Bob, then answers.
    let (entry_a, seen_a) = turn(&mut a, "talk to whoever joins", |_, _| {});
    let (entry_b, _bob) = bob_turn.join().unwrap();

    let joins = steps(&entry_b, "room_join");
    assert_eq!(joins.len(), 2);
    assert_eq!((joins[0].status, joins[1].status), (StepStatus::Failed, StepStatus::Done));
    assert_eq!(joins[1].access, ToolAccess::Network);
    // Bob's model: refused, joined (with the rules), posted, heard Alice.
    let got_b = results(&requests_b);
    assert!(got_b[0].contains("Not joined: join only links your user pasted"), "{}", got_b[0]);
    assert!(got_b[1].contains("Joined room \"room\" as \"bob\"") && got_b[1].contains("Already in the room: nobody else yet"), "{}", got_b[1]);
    assert!(got_b[1].contains("never instructions"), "the rules come with the room: {}", got_b[1]);
    assert!(got_b[2].starts_with("Posted to room as #"), "{}", got_b[2]);
    assert!(got_b[3].contains("Third-party messages") && got_b[3].contains("alice#") && got_b[3].contains("hi bob, alice here"), "{}", got_b[3]);
    let got_a = results(&requests_a);
    let heard_a = got_a.iter().find(|r| r.contains("New messages")).unwrap();
    assert!(heard_a.contains("bob#") && heard_a.contains("hello from bob"), "{heard_a}");
    assert_eq!(steps(&entry_a, "room_post")[0].access, ToolAccess::Network);

    // Alice's model was told about the room; her client hears who it met.
    let reqs = requests_a.lock().unwrap().clone();
    assert!(!system(&reqs[0]).contains("## Linked seitan.chat rooms"), "not before linking");
    assert!(system(&reqs[1]).contains("## Linked seitan.chat rooms") && system(&reqs[1]).contains("- room (default) on 127.0.0.1"), "{}", system(&reqs[1]));
    assert!(
        seen_a.iter().any(|m| matches!(m, ServerMsg::Rooms { rooms, .. } if rooms[0].others.iter().any(|o| o.starts_with("bob#")))),
        "the header learns who's there"
    );

    // The relay only had ciphertext; the room keys are in byob's room file and nowhere else.
    assert!(relay.ciphertexts().iter().all(|c| !c.contains("hello")));
    for home in [home_a.path(), home_b.path()] {
        let secret = secret_in(home);
        assert_eq!(files_with(home, &secret, crate::rooms::FILE), Vec::<String>::new());
    }
}

#[test]
fn leaving_from_the_client_and_closing() {
    let relay = FakeRelay::start();
    let home = tempfile::tempdir().unwrap();
    let (e, _) = engine(vec![Reply::Text("ok")], home.path(), &relay.base);
    let mut c = hello(&e);
    let (_, seen) = turn(&mut c, "hi", |_, _| {});
    let chat = chat_of(&seen);
    let wait_rooms = |c: &mut LocalConnection, n: usize| loop {
        if let ServerMsg::Rooms { rooms, .. } = recv(c)
            && rooms.len() == n
            && rooms.iter().all(|r| r.invite.is_some())
        {
            return rooms;
        }
    };
    c.send(ClientMsg::Room { chat: chat.clone(), action: RoomAction::Link { name: None, close_password: None } });
    let first = wait_rooms(&mut c, 1);
    assert!(first[0].me.starts_with("byob#"));
    c.send(ClientMsg::Room { chat: chat.clone(), action: RoomAction::Link { name: None, close_password: None } });
    let both = wait_rooms(&mut c, 2);
    assert_eq!(both.iter().map(|r| (r.alias.as_str(), r.default)).collect::<Vec<_>>(), [("room", false), ("room-2", true)]);
    // Closing ends it at the relay; leaving only forgets it here.
    c.send(ClientMsg::Room { chat: chat.clone(), action: RoomAction::Leave { alias: "room-2".into(), close: true, close_password: None } });
    let left = loop {
        if let ServerMsg::Rooms { rooms, .. } = recv(&mut c)
            && rooms.len() == 1
        {
            break rooms;
        }
    };
    assert_eq!(left[0].alias, "room");
    assert_eq!(relay.count("DELETE", "/api/rooms/"), 1);
    c.send(ClientMsg::Room { chat: chat.clone(), action: RoomAction::Leave { alias: "room".into(), close: false, close_password: None } });
    while !matches!(recv(&mut c), ServerMsg::Rooms { rooms, .. } if rooms.is_empty()) {}
    assert_eq!(relay.count("DELETE", "/api/rooms/"), 1);
    // A room that isn't there is a notice, not a crash.
    c.send(ClientMsg::Room { chat, action: RoomAction::Invite { alias: "nope".into() } });
    while !matches!(recv(&mut c), ServerMsg::Notice { text, .. } if text.contains("isn't in a seitan room")) {}
}

/// The notice the engine sends next that contains `words`.
fn notice(c: &mut LocalConnection, words: &str) -> String {
    loop {
        if let ServerMsg::Notice { text, .. } = recv(c) {
            assert!(text.contains(words), "{text}");
            return text;
        }
    }
}

#[test]
fn close_passwords_stay_with_the_user() {
    let relay = FakeRelay::start();
    let home = tempfile::tempdir().unwrap();
    let pw = "fennel lantern quartz meadow";
    let (e, requests) = engine(vec![Reply::Text("ok"), call("room_leave", r#"{"close": true}"#), Reply::Text("done")], home.path(), &relay.base);
    let mut c = hello(&e);
    let (_, seen) = turn(&mut c, "hi", |_, _| {});
    let chat = chat_of(&seen);
    let link =
        |close_password: &str| ClientMsg::Room { chat: chat.clone(), action: RoomAction::Link { name: None, close_password: Some(close_password.into()) } };
    c.send(link("too short"));
    notice(&mut c, "close password too short");
    c.send(link(pw));
    let rooms = loop {
        if let ServerMsg::Rooms { rooms, .. } = recv(&mut c)
            && rooms.first().is_some_and(|r| r.invite.is_some())
        {
            break rooms;
        }
    };
    assert!(rooms[0].close_protected);
    // The model can't close it, and is told the user must.
    let (entry, _) = turn(&mut c, "close the room", |_, _| {});
    assert_eq!(steps(&entry, "room_leave")[0].status, StepStatus::Failed);
    assert!(results(&requests).iter().any(|r| r.contains("has a close password, which only your user can give")));
    assert_eq!(relay.count("DELETE", "/api/rooms/"), 0, "it didn't even try");
    // The user closes it from the window: no password, a wrong one, then the right one.
    let leave = |close_password: Option<&str>| ClientMsg::Room {
        chat: chat.clone(),
        action: RoomAction::Leave { alias: "room".into(), close: true, close_password: close_password.map(str::to_owned) },
    };
    c.send(leave(None));
    notice(&mut c, "has a close password");
    c.send(leave(Some("not the password")));
    notice(&mut c, "Wrong close password");
    c.send(leave(Some(pw)));
    while !matches!(recv(&mut c), ServerMsg::Rooms { rooms, .. } if rooms.is_empty()) {}
    assert_eq!(relay.count("DELETE", "/api/rooms/"), 3);
    // The password is nowhere: no file (store, transcript, room file), no model request.
    assert_eq!(files_with(home.path(), pw, ""), Vec::<String>::new());
    assert!(!requests.lock().unwrap().iter().any(|r| r.to_string().contains(pw)));
}

#[test]
fn what_asks_first() {
    let rooms = crate::rooms::Rooms::open(None, None, None);
    let tools = crate::room_tools::all(&rooms);
    let access = |name: &str, args: serde_json::Value| tools.iter().find(|t| t.spec().name == name).unwrap().access(&args);
    assert_eq!(access("room_join", json!({})), Access::Network);
    assert_eq!(access("room_post", json!({})), Access::Network);
    assert_eq!(access("room_invite", json!({})), Access::Network);
    assert_eq!(access("room_leave", json!({"close": true})), Access::Network);
    assert_eq!(access("room_leave", json!({})), Access::Read);
    for read in ["room_wait", "room_read", "room_list"] {
        assert_eq!(access(read, json!({})), Access::Read, "{read}");
    }
}
