//! Headless tests of the plugin card, the Plugins panel and the first-open card: what they
//! draw and what clicking them sends.

use byob_protocol::{PluginLoadError, PluginTest, ServerInfo, Step, View};
use egui::{Event, Pos2, Rect, Shape};

use super::*;

pub(crate) fn info(id: &str, scope: PluginScope, origin: PluginOrigin) -> PluginInfo {
    PluginInfo {
        id: id.into(),
        name: id.into(),
        version: "0.1.0".into(),
        description: format!("The {id} plugin"),
        icon: String::new(),
        scope,
        origin,
        dir: format!("/d/{id}"),
        enabled: true,
        enabled_from: Level::Default,
        trusted: origin != PluginOrigin::Repo,
        declined: false,
        shadowed_by: None,
        tools: vec![],
        skills: vec![],
        agents: vec![],
        commands: vec![],
        servers: vec![],
        backend: None,
        views: vec![],
        settings: vec![],
        network: false,
        problems: vec![],
        last_error: None,
        fingerprint: "0".into(),
        locked: false,
        renderers: vec![],
        starters: vec![],
        superseded_by: None,
        fluid: None,
        logo: false,
        on_demand: false,
        always_load: false,
    }
}

fn weather(set: bool) -> PluginInfo {
    let mut p = info(SCRATCH, PluginScope::Chat, PluginOrigin::Agent);
    p.tools = vec!["get_weather".into()];
    p.settings = vec![PluginSetting { key: "API_KEY".into(), label: "API key".into(), help: None, secret: true, required: true, set }];
    p
}

pub(crate) fn ext(plugins: Vec<PluginInfo>) -> ServerMsg {
    ServerMsg::Extensions(Box::new(Extensions { chat: Some("c".into()), workspace: Some("w".into()), plugins, errors: vec![], slash: vec![], loading: None }))
}

fn card() -> PluginCard {
    PluginCard {
        plugin: SCRATCH.into(),
        scope: PluginScope::Chat,
        action: PluginAction::Made,
        tools: vec!["get_weather".into()],
        added: vec!["get_weather".into()],
        removed: vec![],
        test: Some(PluginTest { ok: false, output: "KeyError: API_KEY".into() }),
        problems: vec![],
        missing_settings: vec!["API key".into()],
    }
}

/// Texts drawn in one frame, with where.
pub(crate) type Texts = Vec<(String, Rect)>;

fn collect(s: &Shape, out: &mut Texts) {
    match s {
        Shape::Text(t) => out.push((t.galley.text().to_owned(), t.visual_bounding_rect())),
        Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
        _ => {}
    }
}

/// Every text in a frame's output.
pub(crate) fn texts_of(out: &egui::FullOutput) -> Texts {
    let mut texts = Vec::new();
    for s in &out.shapes {
        collect(&s.shape, &mut texts);
    }
    texts
}

fn frame(ctx: &egui::Context, events: Vec<Event>, draw: &mut dyn FnMut(&mut egui::Ui)) -> Texts {
    let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 900.0))), events, ..Default::default() };
    let mut out = ctx.run_ui(input, |ui| draw(ui));
    out.textures_delta.clear();
    texts_of(&out)
}

fn click_at(ctx: &egui::Context, at: Pos2, draw: &mut dyn FnMut(&mut egui::Ui)) -> Texts {
    let press = |pressed| Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
    frame(ctx, vec![Event::PointerMoved(at), press(true)], draw);
    frame(ctx, vec![press(false)], draw)
}

fn find(texts: &Texts, label: &str) -> Rect {
    texts.iter().find(|(t, _)| t == label).unwrap_or_else(|| panic!("no {label:?} in {:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>())).1
}

fn click(ctx: &egui::Context, texts: &Texts, label: &str, draw: &mut dyn FnMut(&mut egui::Ui)) -> Texts {
    click_at(ctx, find(texts, label).center(), draw)
}

pub(crate) fn has(texts: &Texts, s: &str) -> bool {
    texts.iter().any(|(t, _)| t.contains(s))
}

#[test]
fn the_card_takes_a_secret_once_and_never_shows_it() {
    let ctx = egui::Context::default();
    let mut p = PluginsUi::default();
    p.apply(&ext(vec![weather(false)]));
    let c = card();
    let t = Tokens::dark();
    frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));
    let texts = frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));
    assert!(has(&texts, "Test run failed") && has(&texts, "KeyError"), "a failed test shows its output");
    assert!(has(&texts, "+get_weather") && has(&texts, "API key"));
    // Type the key into the (password) field and press Enter.
    click(&ctx, &texts, "secret value", &mut |ui| p.card(ui, &t, 9, &c, true));
    let typed = frame(&ctx, vec![Event::Text("sk-very-secret".into())], &mut |ui| p.card(ui, &t, 9, &c, true));
    assert!(!has(&typed, "sk-very-secret"), "a secret field shows dots");
    let enter = Event::Key { key: egui::Key::Enter, physical_key: None, pressed: true, repeat: false, modifiers: egui::Modifiers::NONE };
    frame(&ctx, vec![enter], &mut |ui| p.card(ui, &t, 9, &c, true));
    assert_eq!(p.take(), [ClientMsg::SetPluginSetting { plugin: SCRATCH.into(), key: "API_KEY".into(), value: Some("sk-very-secret".into()) }]);
    assert!(p.drafts.is_empty(), "the value is forgotten once sent");
    // The engine says it is set: "set ✓", never the value.
    p.apply(&ext(vec![weather(true)]));
    frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));
    let after = frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));
    assert!(has(&after, "set ✓") && !has(&after, "sk-very-secret"));
    assert!(after.iter().all(|(_, r)| r.max.y < 300.0), "the card stays compact: {after:?}");
    // Keep it: the scratch plugin is kept under its tool's name.
    click(&ctx, &after, "Keep everywhere", &mut |ui| p.card(ui, &t, 9, &c, true));
    assert_eq!(p.take(), [ClientMsg::KeepPlugin { plugin: SCRATCH.into(), scope: PluginScope::Global, new_id: Some("get-weather".into()) }]);
    click(&ctx, &after, "Keep in this project", &mut |ui| p.card(ui, &t, 9, &c, true));
    assert_eq!(p.take(), [ClientMsg::KeepPlugin { plugin: SCRATCH.into(), scope: PluginScope::Workspace, new_id: Some("get-weather".into()) }]);
    // Files: the panel, on this plugin.
    click(&ctx, &after, "Files", &mut |ui| p.card(ui, &t, 9, &c, true));
    assert!(p.take_open_request() && p.focus.as_deref() == Some(SCRATCH) && p.reveal);
    // An earlier card of the same plugin is only a record: no fields, no Keep.
    let old = frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 8, &c, false));
    assert!(has(&old, "Test run failed") && !has(&old, "Keep everywhere") && !has(&old, "API key"));
    // Light theme, narrow: still draws.
    let light = Tokens::light();
    let narrow = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(320.0, 700.0))), ..Default::default() };
    let mut out = ctx.run_ui(narrow, |ui| p.card(ui, &light, 9, &c, true));
    out.textures_delta.clear();
}

#[test]
fn the_panel_switches_resets_removes_and_shows_errors() {
    let ctx = egui::Context::default();
    ctx.global_style_mut(|s| s.animation_time = 0.0);
    let mut p = PluginsUi::default();
    let mut ws = info("lint", PluginScope::Workspace, PluginOrigin::Agent);
    ws.enabled = false;
    ws.enabled_from = Level::Workspace;
    ws.servers = vec![ServerInfo { name: "srv".into(), state: ServerState::Failed, tools: 0, error: Some("exited".into()) }];
    let global = info("pdf", PluginScope::Global, PluginOrigin::User);
    let mut msg = ext(vec![ws, global]);
    if let ServerMsg::Extensions(e) = &mut msg {
        e.errors = vec![PluginLoadError { scope: PluginScope::Global, path: "/p/broken".into(), message: "bad JSON".into() }];
    }
    p.apply(&msg);
    assert_eq!(p.summary(), Some((1, true)), "one on; a load error is trouble");
    let t = Tokens::dark();
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let texts = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(has(&texts, "bad JSON") && has(&texts, "THIS WORKSPACE") && has(&texts, "EVERYWHERE"));
    // Open the workspace plugin: where its switch comes from, reset, its failed server.
    p.focus = Some("lint".into());
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let open = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(has(&open, "Off: set in this project") && has(&open, "exited"));
    click(&ctx, &open, "Reset", &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(p.take(), [ClientMsg::SetPluginEnabled { scope: ConfigScope::Workspace { id: "w".into() }, plugin: "lint".into(), enabled: None }]);
    // Remove asks first.
    click(&ctx, &open, "Remove…", &mut |ui| p.panel(ui, &t, &Filter::All));
    let asked = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(p.take().is_empty() && has(&asked, "Delete the folder of lint"));
    click(&ctx, &asked, "Remove", &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(p.take(), [ClientMsg::RemovePlugin { plugin: "lint".into(), scope: PluginScope::Workspace }]);
    // A workspace's own settings list only its plugins (for the chat in view's workspace).
    let only = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::Workspace("w".into())));
    assert!(has(&only, "lint") && !has(&only, "pdf") && !has(&only, "bad JSON") && has(&only, "0 of 1 on"));
    let other = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::Workspace("x".into())));
    assert!(has(&other, "Open a chat in this project"));
    // The chat popover's switches act for the chat.
    frame(&ctx, vec![], &mut |ui| p.chat_switches(ui, &t));
    let sw = frame(&ctx, vec![], &mut |ui| p.chat_switches(ui, &t));
    let r = find(&sw, "pdf");
    click_at(&ctx, egui::pos2(r.left() - 10.0, r.center().y), &mut |ui| p.chat_switches(ui, &t));
    assert_eq!(p.take(), [ClientMsg::SetPluginEnabled { scope: ConfigScope::Chat, plugin: "pdf".into(), enabled: Some(false) }]);
}

#[test]
fn the_first_open_card_asks_once_and_not_beside_the_approval_card() {
    let ctx = egui::Context::default();
    let mut p = PluginsUi::default();
    let mut a = info("deploy", PluginScope::Workspace, PluginOrigin::Repo);
    a.servers = vec![ServerInfo { name: "k8s".into(), state: ServerState::Off, tools: 0, error: None }];
    a.network = true;
    let b = info("docs", PluginScope::Workspace, PluginOrigin::Repo);
    p.apply(&ext(vec![a.clone(), b.clone()]));
    let t = Tokens::dark();
    let mut entries: Vec<Entry> = Vec::new();
    frame(&ctx, vec![], &mut |ui| p.trust_card(ui, &t, &entries));
    let texts = frame(&ctx, vec![], &mut |ui| p.trust_card(ui, &t, &entries));
    assert!(has(&texts, "This project brings plugins") && has(&texts, "servers: k8s · uses the internet"));
    click(&ctx, &texts, "Enable all", &mut |ui| p.trust_card(ui, &t, &entries));
    let all = vec!["deploy".to_owned(), "docs".to_owned()];
    assert_eq!(p.take(), [ClientMsg::TrustPlugins { workspace: "w".into(), plugins: all, trust: true }]);
    // Choose…: the picked ones on, the rest declined.
    click(&ctx, &texts, "Choose…", &mut |ui| p.trust_card(ui, &t, &entries));
    assert!(p.choosing.is_some());
    p.choosing = Some(BTreeSet::from(["docs".to_owned()]));
    let chooser = frame(&ctx, vec![], &mut |ui| p.trust_card(ui, &t, &entries));
    click(&ctx, &chooser, "Turn on 1 selected", &mut |ui| p.trust_card(ui, &t, &entries));
    assert_eq!(
        p.take(),
        [
            ClientMsg::TrustPlugins { workspace: "w".into(), plugins: vec!["docs".into()], trust: true },
            ClientMsg::TrustPlugins { workspace: "w".into(), plugins: vec!["deploy".into()], trust: false }
        ]
    );
    // While the turn's approval card asks the same, this card stays away.
    let waiting = Step {
        id: 1,
        tool: TRUST_STEP.into(),
        title: "Turn on this project's plugins".into(),
        access: byob_protocol::ToolAccess::Execute,
        status: StepStatus::Waiting,
        detail: String::new(),
        changes: vec![],
        at: 0,
        media: vec![],
        preview: None,
        artifacts: vec![],
        delegation: None,
        ask: None,
        views: vec![],
        review: None,
    };
    entries.push(Entry {
        id: 2,
        role: byob_protocol::EntryRole::Assistant,
        content: String::new(),
        reasoning: String::new(),
        done: false,
        error: None,
        stats: None,
        steps: vec![waiting],
        undoable: false,
        undone: false,
        attachments: vec![],
    });
    let hidden = frame(&ctx, vec![], &mut |ui| p.trust_card(ui, &t, &entries));
    assert!(!has(&hidden, "This project brings"));
    // Answered (either way): the engine's next list has them decided, and the card is gone.
    entries.clear();
    let mut decided = a;
    decided.trusted = true;
    let mut declined = b;
    declined.declined = true;
    p.apply(&ext(vec![decided, declined]));
    let gone = frame(&ctx, vec![], &mut |ui| p.trust_card(ui, &t, &entries));
    assert!(!has(&gone, "This project brings") && p.undecided().is_empty());
}

fn step_with(id: u64, views: Vec<View>) -> Step {
    Step {
        id,
        tool: "make_tool".into(),
        title: "Made the tool".into(),
        access: byob_protocol::ToolAccess::Execute,
        status: StepStatus::Done,
        detail: String::new(),
        changes: vec![],
        at: 0,
        media: vec![],
        preview: None,
        artifacts: vec![],
        delegation: None,
        ask: None,
        views,
        review: None,
    }
}

fn entry_of(steps: Vec<Step>) -> Entry {
    Entry {
        id: 1,
        role: byob_protocol::EntryRole::Assistant,
        content: String::new(),
        reasoning: String::new(),
        done: true,
        error: None,
        stats: None,
        steps,
        undoable: false,
        undone: false,
        attachments: vec![],
    }
}

/// The plugin card drawn through the view registry is the card drawn directly; only the
/// latest card of a plugin offers actions; other kinds show their fallback.
#[test]
fn views_draw_plugin_cards_as_before_and_unknown_kinds_as_their_fallback() {
    use crate::views::{Renderer, ViewRegistry};
    let ctx = egui::Context::default();
    let t = Tokens::dark();
    let mut p = PluginsUi::default();
    p.apply(&ext(vec![weather(false)]));
    let c = card();
    frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));
    let direct = frame(&ctx, vec![], &mut |ui| p.card(ui, &t, 9, &c, true));

    let mut reg = ViewRegistry::default();
    let entries = vec![entry_of(vec![step_with(8, vec![View::of(&c)]), step_with(9, vec![View::of(&c)])])];
    let latest = reg.latest(&entries);
    let newest = &entries[0].steps[1];
    frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, newest, &latest, &mut p));
    let via = frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, newest, &latest, &mut p));
    let fmt = |x: &Texts| x.iter().map(|(s, r)| format!("{s} @ {r:?}")).collect::<Vec<_>>();
    assert_eq!(fmt(&via), fmt(&direct), "the same card, in the same place");
    let older = frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, &entries[0].steps[0], &latest, &mut p));
    assert!(has(&older, "Test run failed") && !has(&older, "Keep everywhere"), "an earlier card is only a record");

    // A kind nobody registered, and a plugin card from a newer schema: their fallbacks.
    let grid = View { kind: "sheets.grid".into(), v: 1, data: serde_json::json!({"rows": 3}), fallback: "A **grid** of 3 rows".into(), owner: None };
    let newer = View { v: 99, ..View::of(&c) };
    let s = step_with(10, vec![grid.clone(), newer]);
    let texts = frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, &s, &latest, &mut p));
    assert!(has(&texts, "grid") && has(&texts, "of 3 rows"), "{texts:?}");
    assert!(has(&texts, "Plugin scratch") && !has(&texts, "Keep everywhere"), "{texts:?}");
    // An empty fallback still says something.
    let bare = step_with(11, vec![View { kind: "x.y".into(), v: 0, data: serde_json::Value::Null, fallback: String::new(), owner: None }]);
    assert!(has(&frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, &bare, &latest, &mut p)), "can't show"));

    // Registering a renderer draws the kind natively instead.
    fn grid_renderer(ui: &mut egui::Ui, _: &mut crate::views::ViewCx<'_>, v: &View) -> bool {
        ui.label(format!("native grid {}", v.data["rows"]));
        true
    }
    assert!(!reg.has("sheets.grid"));
    reg.register("sheets.grid", Renderer { draw: grid_renderer, key: None });
    let s = step_with(12, vec![grid]);
    let texts = frame(&ctx, vec![], &mut |ui| reg.show_step(ui, &t, &s, &latest, &mut p));
    assert!(has(&texts, "native grid 3") && !has(&texts, "of 3 rows"), "{texts:?}");
}

#[test]
fn a_crashed_backend_is_trouble_and_its_output_shows_the_last_lines() {
    let mut p = info("clicker", PluginScope::Global, PluginOrigin::User);
    p.backend = Some(byob_protocol::BackendInfo { state: "running".into(), starts: 1, ..Default::default() });
    assert!(!has_trouble(&p));
    p.backend = Some(byob_protocol::BackendInfo { state: "crashed".into(), starts: 2, error: Some("exit code 1".into()), ..Default::default() });
    assert!(has_trouble(&p));
    let text: String = (1..=40).map(|i| format!("line {i}\n")).collect();
    let tail = tail_lines(&text, 30);
    assert!(tail.starts_with("line 11\n") && tail.ends_with("line 40"));
}

#[test]
fn bundled_plugins_are_built_in_locked_or_switchable_and_forkable() {
    let ctx = egui::Context::default();
    ctx.global_style_mut(|s| s.animation_time = 0.0);
    let mut p = PluginsUi::default();
    let mut core = info("core-tools", PluginScope::Bundled, PluginOrigin::Bundled);
    core.name = "Files and code".into();
    core.locked = true;
    let mut charts = info("charts", PluginScope::Bundled, PluginOrigin::Bundled);
    charts.name = "Charts".into();
    charts.starters = vec![byob_protocol::StarterDecl { title: "Chart some numbers".into(), prompt: "Make a bar chart".into() }];
    p.apply(&ext(vec![core, charts]));
    assert_eq!(p.summary(), Some((0, false)), "built-in plugins don't count on the header chip");
    let t = Tokens::dark();
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let texts = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(has(&texts, "BUILT IN") && has(&texts, "built in") && has(&texts, "always on"));
    // The locked one's switch does nothing; the other switches like any plugin.
    let r = find(&texts, "Files and code");
    click_at(&ctx, egui::pos2(r.left() - 10.0, r.center().y), &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(p.take().is_empty(), "core plugins can't be switched off");
    let r = find(&texts, "Charts");
    click_at(&ctx, egui::pos2(r.left() - 10.0, r.center().y), &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(p.take(), [ClientMsg::SetPluginEnabled { scope: ConfigScope::Global, plugin: "charts".into(), enabled: Some(false) }]);
    // Fork to edit: a copy everywhere.
    p.focus = Some("charts".into());
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let open = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(!has(&open, "Remove…"), "bundled plugins can't be removed");
    click(&ctx, &open, "Fork to edit", &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(p.take(), [ClientMsg::KeepPlugin { plugin: "charts".into(), scope: PluginScope::Global, new_id: None }]);
    // The locked one isn't in the chat's switches; starters come from switched-on plugins.
    let sw = frame(&ctx, vec![], &mut |ui| p.chat_switches(ui, &t));
    assert!(has(&sw, "Charts") && !has(&sw, "Files and code"));
    assert_eq!(p.starters().len(), 1);
}

/// Plugins sort into what people think they are: connections, what byob can make, yours;
/// byob's own abilities fold away; a broken connection asks to be set up.
#[test]
fn plugins_sort_into_connections_makes_yours_and_abilities() {
    let bundled = |id: &str| info(id, PluginScope::Bundled, PluginOrigin::Bundled);
    assert_eq!(group_of(&bundled("mail")), Group::Connections);
    // seitan rooms reach other people: a connection on the board, not folded away with byob's own.
    assert_eq!(group_of(&bundled("seitan")), Group::Connections);
    assert_eq!(group_of(&bundled("sheets")), Group::Makes);
    assert_eq!(group_of(&bundled("ask-user")), Group::Abilities);
    assert_eq!(group_of(&bundled("help")), Group::Abilities);
    assert_eq!(group_of(&info("weather", PluginScope::Global, PluginOrigin::Agent)), Group::Yours);
    let mut mail = bundled("mail");
    mail.problems = vec!["needs settings: Server".into()];
    assert_eq!(group_of(&mail), Group::NeedsSetup);
}

/// The Plugins page: a header with Add, search, tabs; groups of rows with their state; byob's
/// own abilities folded; a click on a row opens the plugin's page.
#[test]
fn the_plugins_page_lists_groups_and_opens_a_plugin() {
    let ctx = egui::Context::default();
    let mut ui_state = PluginsUi::default();
    let mut mine = info("weather", PluginScope::Global, PluginOrigin::Agent);
    mine.description = "Today's weather".into();
    mine.icon = "globe".into();
    let help = info("help", PluginScope::Bundled, PluginOrigin::Bundled);
    ui_state.apply(&ext(vec![mine, help]));
    let mut query = String::new();
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    let texts = frame(&ctx, vec![], &mut draw);
    for s in ["Plugins", "Add", "Search plugins", "Skills", "Made for you", "Today's weather", "Built into byob · 1"] {
        assert!(has(&texts, s), "{s:?} isn't on the page: {:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    }
    assert!(!has(&texts, "The help plugin"), "abilities start folded");
    // What comes after a board starts below it (tiles never sit under the next heading).
    assert!(find(&texts, "Built into byob · 1").top() > find(&texts, "Today's weather").bottom() + 20.0, "the fold overlaps the board");
    let row = find(&texts, "Today's weather");
    click_at(&ctx, Pos2::new(row.left() + 20.0, row.center().y), &mut draw);
    assert_eq!(ui_state.detail(), Some("weather"));
}

/// A plugin's page: who made it, what to ask it, what it brings; Try in chat starts one.
#[test]
fn a_plugins_page_shows_what_it_brings_and_tries_in_chat() {
    let ctx = egui::Context::default();
    let mut ui_state = PluginsUi::default();
    let mut p = info("weather", PluginScope::Global, PluginOrigin::Agent);
    p.tools = vec!["get_weather".into()];
    p.skills = vec!["forecasts".into()];
    p.starters = vec![byob_protocol::StarterDecl { title: "Weather in Lisbon".into(), prompt: "What's the weather in Lisbon?".into() }];
    ui_state.apply(&ext(vec![p]));
    ui_state.show_detail(Some("weather"));
    let mut query = String::new();
    let mut got = None;
    let mut draw = |ui: &mut egui::Ui| {
        if let Some(a) = ui_state.page(ui, &Tokens::dark(), &mut query) {
            got = Some(a);
        }
    };
    frame(&ctx, vec![], &mut draw);
    let texts = frame(&ctx, vec![], &mut draw);
    for s in ["‹ Plugins", "By byob, on your request", "Try in chat", "Weather in Lisbon", "Tools", "get_weather", "Skills", "forecasts", "Information"] {
        assert!(has(&texts, s), "{s:?} isn't on its page: {:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    }
    let texts = click(&ctx, &texts, "Try in chat", &mut draw);
    drop(texts);
    assert_eq!(got, Some(PageAction::Start("What's the weather in Lisbon?".into())));
}

/// A plugin that needs setup is an outlined slot naming what's missing; "Set up" opens a dialog with
/// only what it can't work without (the rest on an Advanced step); one Save sends it all.
#[test]
fn a_plugin_that_needs_setup_is_set_up_in_a_dialog_with_one_save() {
    let ctx = egui::Context::default();
    let mut ui_state = PluginsUi::default();
    let mut p = weather(false);
    p.scope = PluginScope::Global;
    p.settings.push(PluginSetting {
        key: "CITY".into(),
        label: "Home city".into(),
        help: Some("Where you live".into()),
        secret: false,
        required: false,
        set: false,
    });
    ui_state.apply(&ext(vec![p]));
    let mut query = String::new();
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    let texts = frame(&ctx, vec![], &mut draw);
    assert!(has(&texts, "Needs your API key"), "its tile names what's missing");
    assert!(has(&texts, "scratch is waiting for you"), "and the line under the title says so");
    assert!(has(&texts, "Set up"), "{:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    let texts = click(&ctx, &texts, "Set up", &mut draw);
    drop(texts);
    assert!(ui_state.setup_open.is_some(), "Set up opens the dialog");
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    frame(&ctx, vec![], &mut draw); // a new window measures itself first
    let texts = frame(&ctx, vec![], &mut draw);
    assert!(!has(&texts, "Home city"), "what it can work without waits on the Advanced step");
    for s in ["Set up scratch", "API key", "Show", "Advanced settings", "Kept on this computer only", "Cancel", "Save"] {
        assert!(has(&texts, s), "{s:?} isn't in the form: {:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    }
    assert_eq!(ui_state.detail(), None, "setting up stays on the list");
    ui_state.drafts.insert((SCRATCH.into(), "API_KEY".into()), " k-123 ".into());
    ui_state.drafts.insert((SCRATCH.into(), "CITY".into()), "Lisbon".into());
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    let texts = frame(&ctx, vec![], &mut draw);
    let texts = click(&ctx, &texts, "Save", &mut draw);
    drop(texts);
    let sent: Vec<_> = ui_state
        .out
        .iter()
        .filter_map(|m| if let ClientMsg::SetPluginSetting { key, value, .. } = m { Some((key.clone(), value.clone())) } else { None })
        .collect();
    assert_eq!(sent, [("API_KEY".to_owned(), Some("k-123".to_owned())), ("CITY".to_owned(), Some("Lisbon".to_owned()))]);
    assert!(ui_state.setup_open.is_none(), "saving closes the dialog");
    assert!(ui_state.drafts.values().all(String::is_empty) || ui_state.drafts.is_empty());
}

/// Telegram is something byob connects to: its tile is under Connects to, and its page sets
/// My phone up there (the steps, the token, then pairing), not in a generic dialog.
#[test]
fn telegram_connects_and_sets_up_my_phone_on_its_page() {
    use byob_protocol::phone::{ChannelOption, PhoneState};
    let bundled = |id: &str| info(id, PluginScope::Bundled, PluginOrigin::Bundled);
    assert_eq!(group_of(&bundled("telegram")), Group::Connections);
    assert_eq!(group_of(&bundled("ntfy")), Group::Connections);
    let ctx = egui::Context::default();
    let mut ui_state = PluginsUi::default();
    let mut tg = bundled("telegram");
    tg.name = "Telegram".into();
    tg.enabled = false;
    tg.settings.push(PluginSetting { key: "BOT_TOKEN".into(), label: "Bot token".into(), help: None, secret: true, required: true, set: false });
    ui_state.apply(&ext(vec![tg]));
    let channel = ChannelOption {
        key: "telegram:telegram".into(),
        plugin: "telegram".into(),
        title: "Telegram".into(),
        two_way: true,
        buttons: true,
        setting: Some("BOT_TOKEN".into()),
        setting_label: Some("Bot token".into()),
        ..Default::default()
    };
    ui_state.phone.apply(&ServerMsg::Phone(PhoneState { channels: vec![channel], ..Default::default() }));
    let mut query = String::new();
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    let texts = frame(&ctx, vec![], &mut draw);
    assert!(has(&texts, "Connects to") && has(&texts, "Text you, and read your replies"), "{:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    assert!(find(&texts, "Telegram").top() > find(&texts, "Connects to").bottom(), "on the Connects to board");
    let tile = find(&texts, "Text you, and read your replies");
    click_at(&ctx, Pos2::new(tile.left() + 10.0, tile.center().y), &mut draw);
    assert_eq!(ui_state.detail(), Some("telegram"));
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    frame(&ctx, vec![], &mut draw);
    let texts = frame(&ctx, vec![], &mut draw);
    for s in ["Your phone", "Set up Telegram (about 3 minutes):", "@BotFather", "Save"] {
        assert!(texts.iter().any(|(t, _)| t.contains(s)), "{s:?} isn't on Telegram's page: {:?}", texts.iter().map(|t| &t.0).collect::<Vec<_>>());
    }
    assert!(!has(&texts, "Bot token"), "the token is asked for once, in Your phone");
    ui_state.phone.token = "123456:AAE-secret".into();
    let mut draw = |ui: &mut egui::Ui| {
        ui_state.page(ui, &Tokens::dark(), &mut query);
    };
    let texts = frame(&ctx, vec![], &mut draw);
    let texts = click(&ctx, &texts, "Save", &mut draw);
    drop(texts);
    assert!(
        ui_state.out.contains(&ClientMsg::SetPluginSetting { plugin: "telegram".into(), key: "BOT_TOKEN".into(), value: Some("123456:AAE-secret".into()) }),
        "{:?}",
        ui_state.out
    );
}

/// Settings → Plugins lists an on-demand plugin with its "Always load"; a click sends it.
/// Not on a plugin that's always there, nor with an engine that doesn't say how plugins load.
#[test]
fn the_panel_rows_of_on_demand_plugins_can_always_load() {
    let ctx = egui::Context::default();
    let t = Tokens::dark();
    let mut charts = info("charts", PluginScope::Bundled, PluginOrigin::Bundled);
    charts.on_demand = true;
    let files = info("core-tools", PluginScope::Bundled, PluginOrigin::Bundled);
    let mut p = PluginsUi::default();
    p.apply(&ext(vec![charts.clone(), files.clone()]));
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let old = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert!(!has(&old, "Always load"), "an engine before 13.30");
    let ServerMsg::Extensions(mut e) = ext(vec![charts, files]) else { unreachable!() };
    e.loading = Some(byob_protocol::plugins::PluginLoading::default());
    p.apply(&ServerMsg::Extensions(e));
    frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    let texts = frame(&ctx, vec![], &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(texts.iter().filter(|(s, _)| s == "Always load").count(), 1);
    click(&ctx, &texts, "Always load", &mut |ui| p.panel(ui, &t, &Filter::All));
    assert_eq!(p.take(), [ClientMsg::SetAlwaysLoad { plugin: "charts".into(), on: true }]);
}
