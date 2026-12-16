use byob_protocol::plugins::{ModelLoading, PluginLoad, PluginLoading};

use super::*;
use crate::settings::Tab;
use crate::settings::registry::Key;

const H: f32 = 1400.0;

fn texts(ctx: &egui::Context, app: &mut ByobApp, width: f32, events: Vec<egui::Event>) -> plugins::tests::Texts {
    let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, H))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| app.ui(ui));
    out.textures_delta.clear();
    plugins::tests::texts_of(&out)
}

fn settle(ctx: &egui::Context, app: &mut ByobApp) -> plugins::tests::Texts {
    for _ in 0..4 {
        texts(ctx, app, 1200.0, vec![]);
    }
    texts(ctx, app, 1200.0, vec![])
}

fn click_at(ctx: &egui::Context, app: &mut ByobApp, at: egui::Pos2) -> plugins::tests::Texts {
    let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    for events in [vec![egui::Event::PointerMoved(at)], vec![button(true)], vec![button(false)]] {
        texts(ctx, app, 1200.0, events);
    }
    settle(ctx, app)
}

fn click_text(ctx: &egui::Context, app: &mut ByobApp, text: &str) -> plugins::tests::Texts {
    let drawn = settle(ctx, app);
    let at = drawn.iter().find(|(t, _)| t == text).map(|(_, r)| r.center());
    let at = at.unwrap_or_else(|| panic!("no {text:?} in {:?}", drawn.iter().map(|t| &t.0).collect::<Vec<_>>()));
    click_at(ctx, app, at)
}

fn has(texts: &plugins::tests::Texts, s: &str) -> bool {
    plugins::tests::has(texts, s)
}

/// The plugins an engine of 13.30 reports: sheets and charts load on demand (sheets set to
/// always load), files are always there.
fn ext(loading: Option<PluginLoading>) -> ServerMsg {
    let plugin = |id: &str, name: &str, on_demand: bool, always: bool| {
        let mut p = plugins::tests::info(id, byob_protocol::PluginScope::Bundled, byob_protocol::PluginOrigin::Bundled);
        p.name = name.into();
        (p.on_demand, p.always_load) = (on_demand, always);
        p
    };
    let ServerMsg::Extensions(mut e) = plugins::tests::ext(vec![plugin("sheets", "Spreadsheets", true, true), plugin("charts", "Charts", true, false)]) else {
        unreachable!()
    };
    e.loading = loading;
    ServerMsg::Extensions(e)
}

fn loading(mode: PluginLoad, model: Option<ModelLoading>) -> PluginLoading {
    PluginLoading { mode, model, tokens: [("sheets".to_owned(), 2_140), ("charts".to_owned(), 980)].into(), every: 10_060 }
}

fn sent(fake: &Fake) -> Vec<ClientMsg> {
    std::mem::take(&mut *fake.sent.lock().unwrap())
}

/// Settings → Chats → Load plugins: the two choices with what each is for, what going up
/// front costs, the plugins set to always load; picking one tells the engine.
#[test]
fn load_plugins_is_in_settings_chats_with_its_cost() {
    let ctx = egui::Context::default();
    let fake = Fake::default();
    let mut app = crowded_with(fake.clone());
    fake.inbox.lock().unwrap().push(ext(Some(loading(PluginLoad::WhenNeeded, None))));
    app.open_settings_at(Tab::Defaults);
    let t = settle(&ctx, &mut app);
    assert!(app.setting_shown(Key::PluginLoading));
    for s in [
        "Load plugins",
        "When a chat needs them",
        "Smaller requests, faster replies on local models",
        "Every plugin up front would add about 10,100 tokens to each request.",
        "Set to always load on the Plugins page: Spreadsheets (about 2,100 tokens).",
    ] {
        assert!(has(&t, s), "{s:?} not in {:?}", t.iter().map(|t| &t.0).collect::<Vec<_>>());
    }
    sent(&fake);
    click_text(&ctx, &mut app, "When a chat needs them");
    click_text(&ctx, &mut app, "Always, with every request");
    assert!(sent(&fake).contains(&ClientMsg::SetPluginLoading { mode: PluginLoad::Always }));
    // The engine's answer: every plugin goes; the chat's model may say otherwise.
    fake.inbox.lock().unwrap().push(ext(Some(loading(PluginLoad::Always, Some(ModelLoading { name: "Qwen".into(), mode: PluginLoad::WhenNeeded })))));
    let t = settle(&ctx, &mut app);
    assert!(has(&t, "For hosted models that cache the prompt"));
    assert!(has(&t, "The model of the chat in view, Qwen, has its own setting: only when needed (Settings → Models)."));
    // An engine before 13.30 has no such setting.
    fake.inbox.lock().unwrap().push(ext(None));
    settle(&ctx, &mut app);
    assert!(!app.setting_shown(Key::PluginLoading));
    assert!(!has(&settle(&ctx, &mut app), "Load plugins"));
}

/// The settings search finds it by what people say about a slow first reply.
#[test]
fn searching_prefill_finds_load_plugins() {
    let ctx = egui::Context::default();
    let fake = Fake::default();
    let mut app = crowded_with(fake.clone());
    fake.inbox.lock().unwrap().push(ext(Some(loading(PluginLoad::WhenNeeded, None))));
    for q in ["prefill", "slow first reply", "prompt size"] {
        app.set_settings_search(q);
        settle(&ctx, &mut app);
        assert_eq!(app.appearance.drawn.first().map(|d| d.0), Some(Key::PluginLoading), "{q}");
    }
}

/// On the Plugins page an on-demand plugin's tile has "Always load"; a click sends it. A
/// plugin that's always there anyway has none, nor does anything with an older engine.
#[test]
fn an_on_demand_plugin_can_always_load_from_its_tile() {
    let ctx = egui::Context::default();
    let fake = Fake::default();
    let mut app = crowded_with(fake.clone());
    fake.inbox.lock().unwrap().push(ext(Some(loading(PluginLoad::WhenNeeded, None))));
    // (after the chat it opens on)
    settle(&ctx, &mut app);
    app.open_plugins_page();
    let t = settle(&ctx, &mut app);
    let boxes = t.iter().filter(|(s, _)| s == "Always load").count();
    assert_eq!(boxes, 2, "sheets and charts, not weather or memory");
    // Charts' box: the one nearer its name.
    let charts = t.iter().find(|(s, _)| s == "Charts").map(|(_, r)| *r).unwrap();
    let at = t
        .iter()
        .filter(|(s, _)| s == "Always load")
        .map(|(_, r)| *r)
        .min_by(|a, b| a.center().distance(charts.center()).total_cmp(&b.center().distance(charts.center())))
        .unwrap();
    sent(&fake);
    click_at(&ctx, &mut app, at.center());
    assert_eq!(sent(&fake), [ClientMsg::SetAlwaysLoad { plugin: "charts".into(), on: true }]);
    // Its own page says it too.
    let t = click_text(&ctx, &mut app, "Charts");
    assert!(has(&t, "Loading") && has(&t, "Always load") && has(&t, "Settings → Chats → Load plugins"));
    // Every plugin up front: nothing to choose (the boxes show checked, and do nothing).
    app.plugins.show_detail(None);
    fake.inbox.lock().unwrap().push(ext(Some(loading(PluginLoad::Always, None))));
    let t = settle(&ctx, &mut app);
    let at = t.iter().find(|(s, _)| s == "Always load").map(|(_, r)| *r).unwrap();
    sent(&fake);
    click_at(&ctx, &mut app, at.center());
    assert!(!sent(&fake).iter().any(|m| matches!(m, ClientMsg::SetAlwaysLoad { .. })));
    // An engine before 13.30.
    fake.inbox.lock().unwrap().push(ext(None));
    assert!(!has(&settle(&ctx, &mut app), "Always load"));
}
