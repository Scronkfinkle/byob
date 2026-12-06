use byob_protocol::companions::{
    Companion, CompanionEventKind, CompanionState, CompanionStatus, CompanionView, Goal, Look, Room, RoomView, Shape, update_text,
};
use byob_protocol::routines::{Routine, RoutineView, Trigger};
use egui_phosphor::regular;

use super::*;
use crate::companions::{Tab, View};

const H: f32 = 1400.0;

/// One frame `width` × [`H`] with `events`; the text it drew.
fn texts(ctx: &egui::Context, app: &mut ByobApp, width: f32, events: Vec<egui::Event>) -> plugins::tests::Texts {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, H))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| app.ui(ui));
    out.textures_delta.clear();
    plugins::tests::texts_of(&out)
}

/// Click where `text` (the last drawn that is exactly it, else the first that contains it)
/// was drawn; the text drawn after.
fn click_text(ctx: &egui::Context, app: &mut ByobApp, width: f32, text: &str) -> plugins::tests::Texts {
    let drawn = texts(ctx, app, width, vec![]);
    let at = drawn.iter().rev().find(|(t, _)| t == text).or_else(|| drawn.iter().find(|(t, _)| t.contains(text))).map(|(_, r)| r.center());
    let at = at.unwrap_or_else(|| panic!("no {text:?} in {:?}", drawn.iter().map(|t| &t.0).collect::<Vec<_>>()));
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
        texts(ctx, app, width, events);
    }
    texts(ctx, app, width, vec![])
}

fn sent(fake: &Fake) -> Vec<ClientMsg> {
    std::mem::take(&mut *fake.sent.lock().unwrap())
}

fn has(t: &plugins::tests::Texts, s: &str) -> bool {
    plugins::tests::has(t, s)
}

fn names(t: &plugins::tests::Texts) -> Vec<&String> {
    t.iter().map(|x| &x.0).collect()
}

fn wren() -> CompanionView {
    CompanionView {
        companion: Companion {
            id: "wren".into(),
            name: "Wren".into(),
            look: Look { icon: "bird".into(), color: "#16a34a".into(), shape: Shape::Squircle, glyph: String::new() },
            about: "Keeps an eye on the garden club mail.".into(),
            goals: vec![Goal { id: "g1".into(), text: "Watch the club mail".into(), progress: "Read 3 threads".into(), ..Goal::default() }],
            project: Some("wren-computer".into()),
            home: Some("home-wren".into()),
            ..Companion::default()
        },
        state: CompanionState { next_wake: Some(sidebar::now_ms() + 3_600_000), ..CompanionState::default() },
        routines: vec!["wren-check-in".into()],
        agenda: vec![],
        work: None,
    }
}

fn robin() -> CompanionView {
    CompanionView {
        companion: Companion { id: "robin".into(), name: "Robin".into(), home: Some("home-robin".into()), ..Companion::default() },
        state: CompanionState { status: CompanionStatus::Working, chat: Some("work-robin".into()), ..CompanionState::default() },
        routines: vec![],
        agenda: vec![],
        work: None,
    }
}

fn garden() -> RoomView {
    RoomView {
        room: Room {
            id: "garden".into(),
            name: "Garden".into(),
            members: vec!["wren".into(), "robin".into()],
            lead: Some("wren".into()),
            chat: Some("room-chat".into()),
            ..Room::default()
        },
        busy: false,
    }
}

/// An app whose engine has companions (and `caps` of theirs), with Wren, Robin and a room.
fn with_companions(caps: &[&str]) -> (Fake, ByobApp) {
    let fake = Fake::default();
    let app = crowded_with(fake.clone());
    let mut welcome = Welcome::current();
    welcome.caps.retain(|c| !ALL.contains(&c.as_str()) || caps.contains(&c.as_str()));
    fake.inbox.lock().unwrap().extend([ServerMsg::Welcome(welcome), ServerMsg::Companions { items: vec![wren(), robin()], rooms: vec![garden()] }]);
    (fake, app)
}

const ALL: [&str; 3] = ["companions", "companion_feedback", "rooms"];

fn summary(id: &str, title: &str, origin: Option<&str>) -> ChatSummary {
    ChatSummary {
        id: id.into(),
        title: title.into(),
        updated_at: 5,
        pinned_at: None,
        busy: false,
        workspace: None,
        archived_at: None,
        origin: origin.map(str::to_owned),
    }
}

fn reply(id: u64, content: &str, actor: Option<&str>) -> Entry {
    Entry {
        id,
        role: EntryRole::Assistant,
        content: content.into(),
        reasoning: String::new(),
        done: true,
        error: None,
        stats: None,
        steps: vec![],
        undoable: false,
        undone: false,
        attachments: vec![],
        actor: actor.map(str::to_owned),
        feedback: None,
    }
}

/// Open chat `chat` (as the engine says it opened) with `entries`.
fn open_chat(fake: &Fake, chat: ChatSummary, entries: Vec<Entry>) {
    fake.inbox.lock().unwrap().extend([ServerMsg::ChatOpened { chat: Some(chat), workspace: None }, ServerMsg::Transcript { entries }]);
}

/// Without the engine's cap there's no Companions row; with it, the row and a roster of
/// avatars and names, and a roster row opens that companion's page (not a chat: a new
/// companion's home chat is still empty).
#[test]
fn the_nav_row_and_roster_follow_the_cap() {
    let ctx = egui::Context::default();
    let (_fake, mut app) = with_companions(&[]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&drawn, "Companions"), "an engine without companions: no row");
    assert!(!has(&drawn, "Wren"), "and no roster");
    let (fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&drawn, "Companions"));
    assert!(has(&drawn, "Wren") && has(&drawn, "Robin"), "{:?}", names(&drawn));
    assert!(has(&drawn, "working"), "Robin's status in the roster");
    sent(&fake);
    let page = click_text(&ctx, &mut app, 1100.0, "Wren");
    assert!(!sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { .. })), "no chat opens");
    assert_eq!(app.page, Page::Companions);
    assert!(has(&page, "Talk") && has(&page, "Goals"), "its page: {:?}", names(&page));
}

/// A home chat with nothing said yet introduces its companion and offers things to ask,
/// instead of a blank chat; a click sends one.
#[test]
fn an_empty_home_chat_introduces_its_companion() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    open_chat(&fake, summary("home-wren", "Wren", Some("companion:wren")), vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&drawn, "Keeps an eye on the garden club mail."), "what it's for: {:?}", names(&drawn));
    assert!(has(&drawn, "This is your chat with Wren"), "{:?}", names(&drawn));
    assert!(!has(&drawn, "Ask anything to get started"), "not the blank chat");
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, crate::companions::chat::HOME_STARTERS[0]);
    assert!(
        sent(&fake).iter().any(|m| matches!(m, ClientMsg::SendMessage { text, .. } if text == crate::companions::chat::HOME_STARTERS[0])),
        "the starter is sent"
    );
}

/// The engine's list fills the page: a card each with what it's doing and one action (Talk),
/// rooms as cards; a card opens the companion's page: what it's doing now, Talk and Check
/// in now, its tabs; everything it did, folded, in plain words, opens its chat.
#[test]
fn the_page_lists_companions_and_opens_one() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(app.open_panel("companions"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert_eq!(app.page, Page::Companions);
    for want in ["Wren", "Robin", "Next check-in", "Working", "Talk", "New companion", "Rooms", "Garden", "Wren answers first", "Open"] {
        assert!(has(&page, want), "{want}: {:?}", names(&page));
    }
    assert!(!has(&page, "Edit members") && !has(&page, "Check in now"), "one action a card: {:?}", names(&page));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Talk");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "home-robin")), "Talk opens its home chat");
    app.open_companions(None);
    let page = click_text(&ctx, &mut app, 1100.0, "Wren");
    assert_eq!(app.page, Page::Companions, "{:?}", names(&page));
    assert_eq!(app.companions.view, View::Companion("wren".into()));
    let asked = sent(&fake);
    assert!(asked.iter().any(|m| matches!(m, ClientMsg::ListCompanionActivity { id, before: None } if id == "wren")), "its activity is asked for");
    assert!(asked.iter().any(|m| matches!(m, ClientMsg::ListCompanionFound { id } if id == "wren")), "and what it found");
    for want in ["Overview", "Goals", "Watches", "What it has learned", "Settings", "Talk", "Check in now", "Found for you", "Up next", "Everything Wren did"] {
        assert!(has(&page, want), "{want}: {:?}", names(&page));
    }
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Check in now");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::WakeCompanion { .. })));
    // Its activity arrives: folded until asked for, then in plain words; a line opens its chat.
    let item = |at: i64, kind: &str, title: &str| byob_protocol::ActivityItem {
        at,
        kind: kind.into(),
        title: title.into(),
        chat: Some("work-1".into()),
        ..Default::default()
    };
    let now = sidebar::now_ms();
    fake.inbox.lock().unwrap().push(ServerMsg::CompanionActivity {
        companion: "wren".into(),
        items: vec![item(now, "reported", "Club work day Sat"), item(now - 1000, "woke", "Wren woke: it's time for your check-in")],
    });
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&page, "Checked in"), "folded: {:?}", names(&page));
    let page = click_text(&ctx, &mut app, 1100.0, "Everything Wren did");
    assert!(has(&page, "Checked in") && has(&page, "Told you: Club work day Sat"), "{:?}", names(&page));
    assert!(!page.iter().any(|(t, _)| t.contains("woke")), "in plain words: {:?}", names(&page));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Checked in");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "work-1")));
    // Goals: its progress shows; a changed goal saves.
    app.open_companions(Some("wren"));
    app.companions.tab = Tab::Goals;
    let goals = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&goals, "Progress: Read 3 threads"), "{:?}", names(&goals));
    if let Some(d) = &mut app.companions.draft {
        d.goals[0].text = "Watch the club mail closely".into();
    }
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Save");
    let saved: Vec<Companion> = sent(&fake)
        .into_iter()
        .filter_map(|m| match m {
            ClientMsg::SaveCompanion { companion } => Some(companion),
            _ => None,
        })
        .collect();
    assert_eq!(saved.first().map(|c| c.goals[0].text.as_str()), Some("Watch the club mail closely"));
    assert_eq!(saved[0].goals[0].progress, "Read 3 threads", "its progress is its own");
}

/// The New flow: a look, a purpose, then what it may do alone (Read only first, Never ask
/// not offered); Create sends the companion with that look and the defaults.
#[test]
fn the_new_flow_saves_the_look_and_reads_only() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    assert!(!app.open_panel("companion-new"), "not before the engine listed them (a script's chat would open over it)");
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(app.open_panel("companion-new"));
    let look = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&look, "How it looks") && has(&look, "Icon") && has(&look, "Shape"), "{:?}", names(&look));
    // Regression: a stray "?" under the preview before it had a name.
    assert!(!look.iter().any(|(t, _)| t == "?"), "{:?}", names(&look));
    // Next without a name says what's missing.
    let again = click_text(&ctx, &mut app, 1100.0, "Next");
    assert!(has(&again, "Give your companion a name."));
    if let Some(f) = &mut app.companions.new {
        f.name = "Finch".into();
    }
    click_text(&ctx, &mut app, 1100.0, regular::BIRD);
    click_text(&ctx, &mut app, 1100.0, "Next");
    let purpose = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&purpose, "In a line") && has(&purpose, "Shown under its name."), "{:?}", names(&purpose));
    if let Some(f) = &mut app.companions.new {
        f.tagline = "Watches the overnight tests".into();
        f.about = "You watch the overnight tests and tell me which failed.".into();
        f.goals = vec!["Tell me when a test fails".into()];
    }
    let freedom = click_text(&ctx, &mut app, 1100.0, "Next");
    assert!(has(&freedom, "What it may do alone") && has(&freedom, "Morning check-in"), "{:?}", names(&freedom));
    let menu = click_text(&ctx, &mut app, 1100.0, "Read only: search, read the web, mail and files");
    assert!(has(&menu, "Work freely"), "the choices are open: {:?}", names(&menu));
    assert!(!has(&menu, "Never ask") && !has(&menu, "without ever asking"), "never offered alone");
    texts(
        &ctx,
        &mut app,
        1100.0,
        vec![egui::Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE }],
    );
    let summary = click_text(&ctx, &mut app, 1100.0, "Next");
    assert!(has(&summary, "Meet Finch") && has(&summary, "every day at 8:00 AM") && has(&summary, "Watches the overnight tests"), "{:?}", names(&summary));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Create");
    let saved: Vec<Companion> = sent(&fake)
        .into_iter()
        .filter_map(|m| match m {
            ClientMsg::SaveCompanion { companion } => Some(companion),
            _ => None,
        })
        .collect();
    let c = saved.first().unwrap_or_else(|| panic!("no SaveCompanion"));
    assert!(c.id.is_empty(), "new: the engine makes its id");
    assert_eq!((c.name.as_str(), c.look.icon.as_str(), c.tagline.as_str()), ("Finch", "bird", "Watches the overnight tests"));
    assert_eq!(c.unattended, byob_types::config::Approvals::ReadOnly);
    assert_eq!(c.channels, [byob_types::companion::CHANNEL_DESKTOP]);
    assert_eq!(c.goals.iter().map(|g| g.text.as_str()).collect::<Vec<_>>(), ["Tell me when a test fails"]);
    // The engine lists it: its page opens, offering Check in now.
    let mut finch = wren();
    finch.companion = Companion { id: "finch".into(), ..c.clone() };
    fake.inbox.lock().unwrap().push(ServerMsg::Companions { items: vec![wren(), robin(), finch], rooms: vec![] });
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    let page = if has(&page, "is ready") { page } else { texts(&ctx, &mut app, 1100.0, vec![]) };
    assert_eq!(app.companions.view, View::Companion("finch".into()));
    assert!(has(&page, "Finch is ready"), "{:?}", names(&page));
}

/// A step of Wren's own work waiting for you: the nav row's dot, the inbox on the page and
/// a toast with Open.
#[test]
fn waiting_shows_in_the_inbox_the_dot_and_a_toast() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!app.sidebar.companions_waiting);
    let mut w = wren();
    w.state.waiting = 1;
    w.state.status = CompanionStatus::Waiting;
    fake.inbox.lock().unwrap().extend([
        ServerMsg::Companions { items: vec![w, robin()], rooms: vec![garden()] },
        ServerMsg::CompanionEvent {
            companion: "wren".into(),
            name: "Wren".into(),
            chat: Some("work-7".into()),
            kind: CompanionEventKind::Waiting,
            // As the engine says it: who waits, then the step.
            title: "Wren is waiting for you".into(),
            body: "Send an email to the club".into(),
            step: Some(7),
        },
    ]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    let drawn = if has(&drawn, "Wren is waiting for you") { drawn } else { texts(&ctx, &mut app, 1100.0, vec![]) };
    assert!(app.sidebar.companions_waiting, "the nav row's dot");
    assert!(has(&drawn, "Wren is waiting for you"), "the toast: {:?}", names(&drawn));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Open");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "work-7")), "Open goes to the waiting chat");
    app.open_companions(None);
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Waiting for you") && has(&page, "Send an email to the club"), "{:?}", names(&page));
}

/// Thumbs up or down on a companion's message send feedback, only to an engine that takes
/// it; "Tell it why" sends the words.
#[test]
fn feedback_goes_only_with_the_cap() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    open_chat(&fake, summary("home-wren", "Wren", Some("companion:wren")), vec![reply(4, "Two new books are on sale.", Some("wren"))]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let chat = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&chat, "Wren"), "its name on its message");
    assert!(!chat.iter().any(|(t, _)| t == "byob"), "not byob's: {:?}", names(&chat));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, regular::THUMBS_DOWN);
    let msgs = sent(&fake);
    assert!(
        msgs.iter().any(|m| matches!(m, ClientMsg::Feedback { chat, entry: 4, signal, text } if chat == "home-wren" && signal == "down" && text.is_empty())),
        "{msgs:?}"
    );
    // Down opens "why": its words go too.
    let field = egui::Id::unique(("companion-feedback", 4u64)).with("why");
    ctx.memory_mut(|m| m.request_focus(field));
    texts(&ctx, &mut app, 1100.0, vec![egui::Event::Text("skip the book sales".into())]);
    click_text(&ctx, &mut app, 1100.0, "Send");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::Feedback { signal, text, .. } if signal == "down" && text == "skip the book sales")));
    // An engine without the cap: no thumbs.
    let (fake, mut app) = with_companions(&["companions"]);
    open_chat(&fake, summary("home-wren", "Wren", Some("companion:wren")), vec![reply(4, "Two new books are on sale.", Some("wren"))]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let chat = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&chat, regular::THUMBS_DOWN) && !has(&chat, "Tell it why"));
}

/// A companion's chat: its avatar and name in the header, "Message Wren…" in the box, and
/// a posted digest as a card whose Open work opens the chat it came from.
#[test]
fn a_home_chat_shows_who_and_digests_as_cards() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let digest = update_text("Club work day Sat 9:00", "RSVP sent. 2 new books on your list are on sale.", Some("work-3"));
    open_chat(&fake, summary("home-wren", "Wren", Some("companion:wren")), vec![reply(5, &digest, Some("wren"))]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let chat = texts(&ctx, &mut app, 1100.0, vec![]);
    for want in ["Club work day Sat 9:00", "RSVP sent.", "Open work", "Message Wren…"] {
        assert!(has(&chat, want), "{want}: {:?}", names(&chat));
    }
    assert!(!has(&chat, "Open the chat"), "the link is the card's button");
    assert!(!has(&chat, "A run of"), "a companion's chat isn't a routine's run");
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Open work");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "work-3")));
}

/// In a room's chat, @ and the start of a member's name offers it; picking it completes it.
#[test]
fn mentions_complete_member_names_in_a_room() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    open_chat(&fake, summary("room-chat", "Garden", Some("room:garden")), vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    app.set_draft("hi @wr");
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&drawn, "@Wren") && !has(&drawn, "@Robin"), "{:?}", names(&drawn));
    click_text(&ctx, &mut app, 1100.0, "@Wren");
    assert_eq!(app.input, "hi @Wren ");
}

/// A room's header shows its members' faces and who answers (no "Edit members" link: that's
/// in the title's menu); its footer says who answers instead of a folder, a model and
/// approvals, which mean nothing there (each member answers with its own).
#[test]
fn a_rooms_header_and_footer_say_who_answers() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    open_chat(&fake, summary("plain", "Plain", None), vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let plain = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&plain, "No folder") && has(&plain, "yet-another-extremely-long-model-name"), "an ordinary chat: {:?}", names(&plain));
    open_chat(&fake, summary("room-chat", "Garden", Some("room:garden")), vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&drawn, "Wren answers unless you @mention someone"), "{:?}", names(&drawn));
    assert!(has(&drawn, "Wren answers, or ask @Robin"), "the one who answers anyway isn't offered to @mention: {:?}", names(&drawn));
    for not in ["Edit members", "No folder", "yet-another-extremely-long-model-name"] {
        assert!(!has(&drawn, not), "{not}: {:?}", names(&drawn));
    }
}

/// A companion's watches aren't on the Routines page (they're on its page), and its
/// computer isn't on the Projects page.
#[test]
fn companion_watches_and_computers_stay_off_the_other_pages() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let routine = |id: &str, name: &str, companion: Option<&str>| RoutineView {
        routine: Routine {
            id: id.into(),
            name: name.into(),
            instructions: "Look.".into(),
            companion: companion.map(str::to_owned),
            when: vec![Trigger::Schedule { rule: "FREQ=DAILY".into(), at: "08:00".into(), zone: None, start: None }],
            ..Routine::default()
        },
        schedule: vec!["Every day at 8:00 AM".into()],
        ..RoutineView::default()
    };
    let computer = byob_protocol::WorkspaceSummary {
        id: "wren-computer".into(),
        name: "Wren's computer".into(),
        folder: "/c".into(),
        companion: Some("wren".into()),
        ..Default::default()
    };
    let mine = byob_protocol::WorkspaceSummary { id: "w2".into(), name: "Garden plans".into(), folder: "/g".into(), ..Default::default() };
    fake.inbox.lock().unwrap().extend([
        ServerMsg::Routines { items: vec![routine("loom", "Loom deals", None), routine("wren-check-in", "Wren's morning check-in", Some("wren"))] },
        ServerMsg::Workspaces { items: vec![mine, computer], current: None, root: String::new(), support: Default::default() },
    ]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    app.open_routines(None);
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Loom deals") && !has(&page, "Wren's morning check-in"), "{:?}", names(&page));
    assert!(!has(&page, "Wren's computer"), "nor in the sidebar's projects");
    assert!(app.open_panel("projects"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Garden plans") && !has(&page, "Wren's computer"), "{:?}", names(&page));
    // Wren's page lists its watch, and Add watch opens the editor for one of its own.
    app.open_companions(Some("wren"));
    app.companions.tab = Tab::Watches;
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Wren's morning check-in"), "{:?}", names(&page));
    click_text(&ctx, &mut app, 1100.0, "Add watch");
    assert_eq!(app.page, Page::Routines);
    if let Some(e) = &mut app.routines.editor {
        e.name = "Overnight tests".into();
        e.instructions = "Look at the test results.".into();
    }
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Create routine");
    let saved = crate::routines::page::sent_saves(&sent(&fake));
    assert_eq!(saved.first().and_then(|r| r.companion.as_deref()), Some("wren"), "the watch is Wren's");
}

/// On a phone the page is the whole screen, with a way back.
#[test]
fn on_a_phone_the_page_is_full_screen() {
    let ctx = egui::Context::default();
    let (_fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 400.0, vec![]);
    app.open_companions(None);
    app.sidebar.set_open(false);
    let page = texts(&ctx, &mut app, 400.0, vec![]);
    assert!(has(&page, "← Chat") && has(&page, "Wren") && has(&page, "Talk"), "{:?}", names(&page));
    assert!(!has(&page, "Search"), "no chat list beside it");
    let card = page.iter().find(|(t, _)| t == "Talk").map(|(_, r)| *r);
    assert!(card.is_some_and(|r| r.right() <= 400.0), "inside the screen: {card:?}");
    // A companion's page: its actions and what needs you stay inside the screen too.
    let mut w = wren();
    w.state.waiting = 1;
    fake_list(&_fake, vec![w, robin()]);
    texts(&ctx, &mut app, 400.0, vec![]);
    app.companions.apply(&waiting_event(7, "Send an email to the club"), false);
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 400.0, vec![]);
    for want in ["Allow", "Deny", "Check in now", "Talk"] {
        let r = page.iter().find(|(t, _)| t == want).map(|(_, r)| *r);
        assert!(r.is_some_and(|r| r.right() <= 400.0), "{want} inside the screen: {r:?} {:?}", names(&page));
    }
    // Regression: the tabs wrapped, "Settings" landing on the underline of "Overview". Now
    // one row, side by side, all on the screen.
    let tabs: Vec<egui::Rect> = ["Overview", "Goals", "Watches", "Learned", "Settings"]
        .iter()
        .map(|n| page.iter().find(|(t, _)| t == n).map(|(_, r)| *r).unwrap_or_else(|| panic!("{n}: {:?}", names(&page))))
        .collect();
    for pair in tabs.windows(2) {
        assert!((pair[0].top() - pair[1].top()).abs() < 1.0, "one row: {tabs:?}");
        assert!(pair[0].right() < pair[1].left(), "side by side: {tabs:?}");
    }
    assert!(tabs.iter().all(|r| r.left() >= 0.0 && r.right() <= 400.0), "on the screen: {tabs:?}");
    click_text(&ctx, &mut app, 400.0, "← Companions");
    click_text(&ctx, &mut app, 400.0, "← Chat");
    assert_eq!(app.page, Page::Chat);
}

fn fake_list(fake: &Fake, items: Vec<CompanionView>) {
    fake.inbox.lock().unwrap().push(ServerMsg::Companions { items, rooms: vec![garden()] });
}

/// As the engine says it: who waits in the title, the step in the body.
fn waiting_event(step: u64, what: &str) -> ServerMsg {
    ServerMsg::CompanionEvent {
        companion: "wren".into(),
        name: "Wren".into(),
        chat: Some("work-7".into()),
        kind: CompanionEventKind::Waiting,
        title: "Wren is waiting for you".into(),
        body: what.into(),
        step: Some(step),
    }
}

/// What needs you leads its page: what it waits on (in its status too), answered right there
/// with Allow or Deny; a question it asked, answered in its chat or set aside.
#[test]
fn what_needs_you_is_answered_on_its_page() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let mut w = wren();
    w.state.waiting = 1;
    fake_list(&fake, vec![w, robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    fake.inbox.lock().unwrap().push(waiting_event(7, "Send an email to the club"));
    texts(&ctx, &mut app, 1100.0, vec![]);
    let question = byob_protocol::ActivityItem {
        at: sidebar::now_ms() - 60_000,
        kind: "question".into(),
        title: "Which Saturday suits you?".into(),
        body: "The club has two work days.".into(),
        chat: Some("home-wren".into()),
        entry: Some(12),
        ..Default::default()
    };
    // One you already answered in its chat (the engine says) doesn't need you.
    let answered = byob_protocol::ActivityItem {
        at: sidebar::now_ms() - 120_000,
        title: "Cedar or pine?".into(),
        entry: Some(10),
        status: Some("answered".into()),
        ..question.clone()
    };
    fake.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![question, answered] });
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&page, "Wren asks: Cedar or pine?"), "{:?}", names(&page));
    for want in
        ["Needs you", "Waiting for you: Send an email to the club", "Send an email to the club", "Allow", "Deny", "Wren asks: Which Saturday suits you?"]
    {
        assert!(has(&page, want), "{want}: {:?}", names(&page));
    }
    sent(&fake);
    let page = click_text(&ctx, &mut app, 1100.0, "Allow");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::Approve { step: 7, answer: byob_protocol::ApprovalAnswer::Allow })));
    assert!(!has(&page, "Allow"), "answered: the row goes at once: {:?}", names(&page));
    click_text(&ctx, &mut app, 1100.0, "Answer");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "home-wren")), "Answer goes to its chat");
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&page, "Needs you"), "answered, the question is set aside: {:?}", names(&page));
}

/// What it found for you, newest first, with thumbs (feedback on its message in your chat)
/// and Open in chat; what it does next, with Not interested and Done; what it's doing now.
#[test]
fn its_page_shows_what_it_found_and_does_next() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let mut w = wren();
    w.state.status = CompanionStatus::Working;
    w.state.chat = Some("work-9".into());
    w.agenda = vec![
        byob_protocol::companions::AgendaItem {
            id: "a1".into(),
            title: "Compare shed kits".into(),
            why: "You want a shed by spring".into(),
            from: "goal".into(),
            status: byob_protocol::companions::AgendaStatus::Doing,
            findings: "Two fit the slab".into(),
            ..Default::default()
        },
        byob_protocol::companions::AgendaItem { id: "a2".into(), title: "Site inputs".into(), ..Default::default() },
        // As models write it: ids for its goal and your chat.
        byob_protocol::companions::AgendaItem {
            id: "a3".into(),
            title: "Find a third kit".into(),
            why: "g1: the shortlist has only two dependable options. From chat c1a24a908dbf0.".into(),
            chat: Some("c1a24a908dbf0".into()),
            ..Default::default()
        },
    ];
    w.work = Some(byob_protocol::companions::WorkState {
        pace: byob_protocol::companions::Pace::Always,
        free: true,
        doing: Some("Compare shed kits".into()),
        next: None,
        runs_today: 3,
        tokens_today: 120_000,
        run_budget: None,
        token_budget: None,
        held_today: 0,
        note: String::new(),
    });
    fake_list(&fake, vec![w.clone(), robin()]);
    let found = byob_protocol::ActivityItem {
        at: sidebar::now_ms() - 3_600_000,
        kind: "finding".into(),
        title: "Two shed kits under budget".into(),
        body: "Both fit the slab by the fence.".into(),
        chat: Some("home-wren".into()),
        entry: Some(12),
        ..Default::default()
    };
    fake.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![found] });
    texts(&ctx, &mut app, 1100.0, vec![]);
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    for want in [
        "Working on: Compare shed kits",
        "Then: Site inputs",
        "Watch it work",
        "Finding",
        "Two shed kits under budget",
        "Both fit the slab by the fence.",
        "Open in chat",
        "Compare shed kits (working on it)",
        "You want a shed by spring",
        "From its goals",
        "So far: Two fit the slab",
        "Not interested",
        "Always working",
        // Regression: Up next showed raw ids ("g1; … From chat c1a24a908dbf0").
        "The shortlist has only two dependable options.",
        "For your goal",
        "\u{201c}Watch the club mail\u{201d}",
        "From a chat of yours:",
    ] {
        assert!(has(&page, want), "{want}: {:?}", names(&page));
    }
    assert!(!page.iter().any(|(t, _)| t.contains("c1a24a908dbf0") || t.contains("g1")), "no ids: {:?}", names(&page));
    // The chat it came from, by its title once known, opens.
    fake.inbox.lock().unwrap().push(ServerMsg::Chats {
        pinned: vec![],
        recent: vec![summary("c1a24a908dbf0", "Small shed foundation", None)],
        after: None,
        next: None,
    });
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "From your chat"), "{:?}", names(&page));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Small shed foundation");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "c1a24a908dbf0")), "the chat it came from opens");
    app.open_companions(Some("wren"));
    texts(&ctx, &mut app, 1100.0, vec![]);
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, regular::THUMBS_UP);
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::Feedback { chat, entry: 12, signal, .. } if chat == "home-wren" && signal == "up")));
    click_text(&ctx, &mut app, 1100.0, "Open in chat");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "home-wren")));
    app.open_companions(Some("wren"));
    texts(&ctx, &mut app, 1100.0, vec![]);
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Not interested");
    assert!(
        sent(&fake)
            .iter()
            .any(|m| matches!(m, ClientMsg::SetAgendaItem { item, status: byob_protocol::companions::AgendaStatus::Dropped, .. } if item == "a3"))
    );
    click_text(&ctx, &mut app, 1100.0, "Watch it work");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "work-9")));
    // Regression: paused partway through an item, it still said "(working on it)".
    w.companion.awake = false;
    w.state.status = CompanionStatus::Idle;
    fake_list(&fake, vec![w, robin()]);
    app.open_companions(Some("wren"));
    texts(&ctx, &mut app, 1100.0, vec![]);
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Compare shed kits (started)") && !has(&page, "Compare shed kits (working on it)"), "{:?}", names(&page));
}

/// Regression: a question it asked you showed only under its page's Needs you; the sidebar
/// said "resting" and its card "Resting until …". Now what each found is asked for with the
/// list, and an open question needs you like an approval: the sidebar, the nav row's dot,
/// its card ("Asks you: …", Review); answered, it rests again.
#[test]
fn an_open_question_needs_you_everywhere() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&["companions", "companion_feedback", "rooms", "companion_found"]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let asked = sent(&fake);
    for id in ["wren", "robin"] {
        assert!(asked.iter().any(|m| matches!(m, ClientMsg::ListCompanionFound { id: i } if i == id)), "{id}: {asked:?}");
    }
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&drawn, "needs you") && !app.sidebar.companions_waiting, "{:?}", names(&drawn));
    let question = byob_protocol::ActivityItem {
        at: sidebar::now_ms() - 60_000,
        kind: "question".into(),
        title: "Which spot for the shed?".into(),
        chat: Some("home-wren".into()),
        entry: Some(12),
        ..Default::default()
    };
    fake.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![question.clone()] });
    texts(&ctx, &mut app, 1100.0, vec![]);
    let drawn = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&drawn, "needs you"), "the sidebar: {:?}", names(&drawn));
    assert!(app.sidebar.companions_waiting, "the nav row's dot");
    assert!(app.sidebar.roster.iter().any(|r| r.id == "wren" && r.waiting && r.status == CompanionStatus::Waiting));
    assert!(app.open_panel("companions"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Asks you: Which spot for the shed?") && has(&page, "Review"), "its card: {:?}", names(&page));
    // You answered in its chat: it replied (its state moved), so it's asked again.
    let mut busy = wren();
    busy.state.status = CompanionStatus::Working;
    fake_list(&fake, vec![busy, robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::ListCompanionFound { id } if id == "wren")));
    let answered = byob_protocol::ActivityItem { status: Some("answered".into()), ..question };
    fake.inbox.lock().unwrap().push(ServerMsg::CompanionFound { companion: "wren".into(), items: vec![answered] });
    fake_list(&fake, vec![wren(), robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    // Regression: after a reconnect (the engine restarted, or the tab came back) nothing was
    // asked again until a companion's state moved, so a question asked meanwhile went unseen.
    sent(&fake);
    let mut welcome = Welcome::current();
    welcome.caps.retain(|c| !ALL.contains(&c.as_str()) || ["companions", "companion_feedback", "rooms", "companion_found"].contains(&c.as_str()));
    fake.inbox.lock().unwrap().push(ServerMsg::Welcome(welcome));
    fake_list(&fake, vec![wren(), robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let again = sent(&fake);
    for id in ["wren", "robin"] {
        assert!(again.iter().any(|m| matches!(m, ClientMsg::ListCompanionFound { id: i } if i == id)), "{id} asked again: {again:?}");
    }
    texts(&ctx, &mut app, 1100.0, vec![]);
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(!has(&page, "Asks you") && !app.sidebar.companions_waiting, "{:?}", names(&page));
}

/// Regression: the line under its name was its persona, written as instructions ("You help
/// with the user's…"). Now its tagline, or a line said of it; the persona stays in Goals.
/// And the quiet hours' note says what they hold: its own work and its notifications.
#[test]
fn its_page_says_what_its_for_in_a_line() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let mut w = wren();
    w.companion.about = "You keep an eye on the user's garden club mail. Be brief and warm.".into();
    fake_list(&fake, vec![w.clone(), robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Keeps an eye on your garden club mail."), "{:?}", names(&page));
    assert!(!page.iter().any(|(t, _)| t.starts_with("You keep")), "{:?}", names(&page));
    w.companion.tagline = "Garden club mail, in a line".into();
    fake_list(&fake, vec![w, robin()]);
    texts(&ctx, &mut app, 1100.0, vec![]);
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Garden club mail, in a line"), "{:?}", names(&page));
    app.companions.tab = Tab::Settings;
    let settings = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&settings, "No work of its own then") && !has(&settings, "no check-ins of its own"), "{:?}", names(&settings));
}

/// A script (or a screenshot) opens a companion's page at a tab.
#[test]
fn a_companions_page_opens_at_a_tab() {
    let ctx = egui::Context::default();
    let (_fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(app.open_panel("companion:wren:settings"));
    assert_eq!((app.companions.view.clone(), app.companions.tab), (View::Companion("wren".into()), Tab::Settings));
    assert!(app.open_panel("companion:wren:history"));
    assert!(app.companions.tab == Tab::Overview && app.companions.history_open);
    assert!(!app.open_panel("companion:wren:nonsense"));
    assert!(!app.open_panel("companion:nobody:goals"));
}

/// Regression: a paused companion's card and page still offered Check in now (it looked
/// pressable and did nothing).
#[test]
fn a_paused_companion_offers_no_check_in_now() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    let mut paused = wren();
    paused.companion.awake = false;
    fake.inbox.lock().unwrap().push(ServerMsg::Companions { items: vec![paused, robin()], rooms: vec![] });
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(app.open_panel("companions"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Paused") && has(&page, "Resume"), "its card offers Resume: {:?}", names(&page));
    app.open_companions(Some("wren"));
    let page = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&page, "Paused") && has(&page, "Resume") && !page.iter().any(|(t, _)| t == "Check in now"), "{:?}", names(&page));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Resume");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::SetCompanionAwake { awake: true, .. })));
}

/// Deleting a companion can take everything of it (notes, history, files and chats); then
/// there are no work chats to keep.
#[test]
fn deleting_a_companion_can_forget_it() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    texts(&ctx, &mut app, 1100.0, vec![]);
    app.open_companions(Some("wren"));
    app.companions.ask_delete("wren");
    texts(&ctx, &mut app, 1100.0, vec![]);
    let dialog = texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(has(&dialog, "Keep its work chats") && has(&dialog, "Its files stay"), "{:?}", names(&dialog));
    let dialog = click_text(&ctx, &mut app, 1100.0, "Also delete its notes, history and files");
    assert!(!has(&dialog, "Keep its work chats") && has(&dialog, "nothing of it stays"), "{:?}", names(&dialog));
    sent(&fake);
    click_text(&ctx, &mut app, 1100.0, "Delete");
    assert!(
        sent(&fake).iter().any(|m| matches!(m, ClientMsg::DeleteCompanion { id, keep_chats: false, forget: true } if id == "wren")),
        "it asks for all of it to go"
    );
}

/// Regression: a `ChatOpened` this window never asked for (another client connecting, a chat
/// deleted elsewhere) took it off the Companions page to the chat.
#[test]
fn a_chat_opened_it_didnt_ask_for_leaves_the_page_alone() {
    let ctx = egui::Context::default();
    let (fake, mut app) = with_companions(&ALL);
    // The answer to its hello.
    fake.inbox.lock().unwrap().push(ServerMsg::ChatOpened { chat: None, workspace: None });
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert!(app.open_panel("companions"));
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert_eq!(app.page, Page::Companions);
    fake.inbox.lock().unwrap().push(ServerMsg::ChatOpened { chat: None, workspace: None });
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert_eq!(app.page, Page::Companions, "nothing here asked for a chat");
    // A chat it asked for that never came (deleted meanwhile) doesn't make the next one it
    // didn't ask for its answer.
    app.talk_to("robin");
    sent(&fake);
    assert!(app.open_panel("companions"));
    fake.inbox.lock().unwrap().push(ServerMsg::ChatOpened { chat: Some(summary("elsewhere", "Other", None)), workspace: None });
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert_eq!(app.page, Page::Companions, "not the chat it asked for");
    // Talk asks for its home chat: that one takes the space.
    app.talk_to("wren");
    assert!(sent(&fake).iter().any(|m| matches!(m, ClientMsg::OpenChat { id } if id == "home-wren")));
    fake.inbox.lock().unwrap().push(ServerMsg::ChatOpened { chat: Some(summary("home-wren", "Wren", Some("companion:wren"))), workspace: None });
    texts(&ctx, &mut app, 1100.0, vec![]);
    assert_eq!(app.page, Page::Chat);
}
