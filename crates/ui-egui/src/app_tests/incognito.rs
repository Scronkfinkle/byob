use super::*;

/// One frame 1000 × 700 with `events`; every piece of text it drew.
fn frame(ctx: &egui::Context, app: &mut ByobApp, events: Vec<egui::Event>) -> String {
    fn walk(shape: &egui::Shape, out: &mut String) {
        match shape {
            egui::Shape::Text(t) => {
                out.push_str(t.galley.text());
                out.push('\n');
            }
            egui::Shape::Vec(v) => v.iter().for_each(|s| walk(s, out)),
            _ => {}
        }
    }
    let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1000.0, 700.0));
    let input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| app.ui(ui));
    out.textures_delta.clear();
    let mut text = String::new();
    out.shapes.iter().for_each(|s| walk(&s.shape, &mut text));
    text
}

fn ready(incognito: bool) -> EngineState {
    EngineState { link: Link::Ok, onboarded: true, incognito, ..Default::default() }
}

fn secret() -> ChatSummary {
    ChatSummary {
        id: "i".into(),
        title: "Secret plans".into(),
        updated_at: 5,
        pinned_at: None,
        busy: false,
        workspace: None,
        archived_at: None,
        origin: None,
        incognito: true,
    }
}

/// A new incognito chat says what it is: the Incognito label in the header and, while it's
/// empty, the honest note (nothing saved here; the model's server and installed plugins may
/// still keep things). Once it exists it is listed under Incognito, and nothing about it goes
/// into this device's prefs: not its unsent text (nor the new chat's), when it was seen,
/// whether it's quiet, or its open tabs. Ctrl+Shift+N starts one.
#[test]
fn an_incognito_chat_says_so_and_leaves_nothing_in_the_prefs() {
    let fake = Fake::default();
    let mut app = ByobApp::new(Box::new(fake.clone()), "test");
    let ctx = egui::Context::default();
    fake.inbox.lock().unwrap().extend([
        ServerMsg::Welcome(byob_protocol::Welcome::current()),
        ServerMsg::State(ready(true)),
        ServerMsg::ChatOpened { chat: None, workspace: None },
        ServerMsg::Transcript { entries: vec![] },
    ]);
    for _ in 0..3 {
        frame(&ctx, &mut app, vec![]);
    }
    let text = frame(&ctx, &mut app, vec![]);
    assert!(text.contains("Incognito\n"), "{text}");
    assert!(text.contains("nothing of this chat is saved on this computer"), "{text}");
    assert!(text.contains("The model's server still sees the conversation"), "{text}");
    assert!(app.header_rects.incognito != egui::Rect::NOTHING);
    app.input = "half a secret".into();
    assert!(app.sidebar_prefs().drafts.is_empty(), "the new incognito chat's text isn't kept");

    // It exists now: listed apart, and kept out of the prefs.
    fake.inbox.lock().unwrap().extend([
        ServerMsg::ChatUpdated(secret()),
        ServerMsg::State(ready(true)),
        ServerMsg::ChatOpened { chat: Some(secret()), workspace: None },
        ServerMsg::Transcript { entries: vec![] },
    ]);
    frame(&ctx, &mut app, vec![]);
    let text = frame(&ctx, &mut app, vec![]);
    assert!(text.contains("Secret plans") && text.contains("Incognito\n"), "{text}");
    assert_eq!(app.sidebar.incognito_chats().len(), 1);
    app.input = "more secrets".into();
    app.sidebar.quiet.insert("i".into());
    app.sidebar.seen.insert("i".into(), 5);
    let mut tabs = pane::ChatTabs::default();
    tabs.chat = "i".into();
    tabs.tabs = vec!["doc".into()];
    app.artifacts.set_pane_prefs(pane::PanePrefs { chats: vec![tabs], ..Default::default() });
    let (prefs, pane) = (app.sidebar_prefs(), app.pane_prefs());
    assert!(prefs.drafts.is_empty() && !prefs.seen.contains_key("i") && !prefs.quiet.contains("i"), "{prefs:?}");
    assert!(pane.chats.is_empty(), "{pane:?}");

    // Ctrl+Shift+N: another one.
    let keys = egui::Event::Key {
        key: egui::Key::N,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    };
    frame(&ctx, &mut app, vec![keys]);
    assert!(fake.sent.lock().unwrap().iter().any(|m| matches!(m, ClientMsg::NewIncognitoChat)));

    // Ended: gone from the list.
    fake.inbox.lock().unwrap().push(ServerMsg::ChatDeleted { id: "i".into() });
    frame(&ctx, &mut app, vec![]);
    assert!(app.sidebar.incognito_chats().is_empty());
}

/// A normal chat has no Incognito label nor note; an engine without incognito chats gets
/// no Ctrl+Shift+N.
#[test]
fn other_chats_and_older_engines_show_nothing_of_it() {
    let fake = Fake::default();
    let mut app = ByobApp::new(Box::new(fake.clone()), "test");
    let ctx = egui::Context::default();
    let mut welcome = byob_protocol::Welcome::current();
    welcome.caps.retain(|c| c != byob_protocol::version::CAP_INCOGNITO);
    fake.inbox.lock().unwrap().extend([
        ServerMsg::Welcome(welcome),
        ServerMsg::State(ready(false)),
        ServerMsg::ChatOpened { chat: None, workspace: None },
        ServerMsg::Transcript { entries: vec![] },
    ]);
    for _ in 0..3 {
        frame(&ctx, &mut app, vec![]);
    }
    let text = frame(&ctx, &mut app, vec![]);
    assert!(!text.contains("Incognito") && !text.contains("saved on this computer"), "{text}");
    assert_eq!(app.header_rects.incognito, egui::Rect::NOTHING);
    let keys = egui::Event::Key {
        key: egui::Key::N,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::COMMAND.plus(egui::Modifiers::SHIFT),
    };
    frame(&ctx, &mut app, vec![keys]);
    assert!(!fake.sent.lock().unwrap().iter().any(|m| matches!(m, ClientMsg::NewIncognitoChat)));
}
