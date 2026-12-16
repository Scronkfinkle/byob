//! What every request costs before the user says a word: the system prompt and the tool
//! definitions a new chat's first request carries with byob's bundled plugins, measured per
//! plugin (by switching each off), and a budget the first request must stay under so the
//! bloat can't creep back.
//!
//! `cargo test -p byob-agent prompt_budget -- --ignored --nocapture` prints the table.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use byob_llm::budget::estimate_tokens;
use byob_llm::{ToolSpec, toolprompt};
use byob_protocol::{ClientMsg, Connection, ServerMsg};
use byob_store::Paths;
use byob_tools::ArtifactTypes;
use byob_types::InferenceConfig;

use crate::extensions::PluginsConfig;
use crate::extensions_tests::{recv, system, turn};
use crate::loop_tests::{Reply, Requests, call, fake_llm};
use crate::natives::{Natives, bundled_plugins};
use crate::{EngineConfig, EngineHandle, Policy};

/// Settings that switch on the plugins that ship off for want of an account.
fn accounts() -> BTreeMap<String, BTreeMap<String, String>> {
    let kv = |pairs: &[(&str, &str)]| pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect::<BTreeMap<_, _>>();
    BTreeMap::from([
        ("mail".to_owned(), kv(&[("USERNAME", "me@example.com"), ("PASSWORD", "x")])),
        ("calendar".to_owned(), kv(&[("CALDAV_URL", "https://example.com/dav"), ("USERNAME", "me"), ("PASSWORD", "x")])),
        ("telegram".to_owned(), kv(&[("BOT_TOKEN", "1:x")])),
        ("ntfy".to_owned(), kv(&[("TOPIC", "t")])),
    ])
}

/// The app's natives (`apps/byob/src/extensions.rs`), with the code-running section of an
/// unsandboxed `Exec`.
fn natives(exec_prompt: String) -> Natives {
    Natives::builtin()
        .prompt("exec", move |_| exec_prompt.clone())
        .backend(byob_sheets::ID, byob_sheets::factory())
        .backend(byob_web_tools::ID, byob_web_tools::factory())
        .backend(byob_memory::ID, byob_memory::factory(None))
        .backend(byob_calendar::ID, byob_calendar::factory())
        .backend(byob_mail::ID, byob_mail::factory())
        .backend(byob_telegram::ID, byob_telegram::factory())
        .backend(byob_help::ID, byob_help::factory())
}

/// The app's base tools: the built-ins and the code-running ones. Returns the exec section.
fn base_tools(reg: &mut byob_tools::Registry, data: &Path) -> String {
    byob_tools::register_builtins_with(reg, &ArtifactTypes::builtin());
    let exec = byob_exec::Exec::new(byob_exec::Mode::Unsandboxed, Some(data.to_path_buf()));
    let prompt = exec.prompt().unwrap_or_default();
    byob_exec::register(reg, exec);
    prompt
}

fn plugins_config(home: &Path, exec_prompt: String) -> PluginsConfig {
    PluginsConfig {
        bundled_cache: Some(home.join("bundled-plugins")),
        global_roots: vec![home.join("plugins")],
        global_skills: Some(home.join("skills")),
        scratch_root: Some(home.join("chats")),
        python: byob_plugins::default_python(),
        bundled: bundled_plugins(),
        natives: natives(exec_prompt),
        ..Default::default()
    }
}

/// A new chat's first request, from a real engine.
struct Request {
    system: String,
    tools_json: String,
    specs: Vec<ToolSpec>,
    /// Tool → the plugin that offers it (as clients see it); tools of none are byob's own.
    owners: BTreeMap<String, String>,
    /// Switched-on plugins.
    on: Vec<String>,
}

impl Request {
    fn tool_tokens(&self, name: &str) -> (usize, usize) {
        let Some(s) = self.specs.iter().find(|s| s.name == name) else { return (0, 0) };
        let native = serde_json::json!({"type": "function", "function": {"name": s.name, "description": s.description, "parameters": s.parameters}});
        let prompt = serde_json::json!({"name": s.name, "description": s.description, "parameters": s.parameters});
        (tok(&native.to_string()), tok(&prompt.to_string()))
    }

    /// (native tokens, prompt-tools tokens): the system prompt and the tool definitions.
    fn totals(&self) -> (usize, usize) {
        let tp = toolprompt::tool_prompt(&self.specs);
        (tok(&self.system) + tok(&self.tools_json), tok(&self.system) + tok(&tp))
    }
}

/// byob as the app sets it up (bundled plugins, the app's natives and base tools) over a
/// scripted model, with a client connected.
struct App {
    _engine: EngineHandle,
    c: crate::LocalConnection,
    requests: Requests,
    ext: Option<byob_protocol::Extensions>,
    _home: tempfile::TempDir,
    _ws: tempfile::TempDir,
}

impl App {
    fn new(script: Vec<Reply>, tune: impl FnOnce(&mut EngineConfig)) -> Self {
        let home = tempfile::tempdir().unwrap();
        let ws_dir = tempfile::tempdir().unwrap();
        let ws = ws_dir.path().canonicalize().unwrap();
        let (url, requests): (String, Requests) = fake_llm(script, "final answer");
        let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
        config.workspace = ws;
        config.register_workspace = true;
        let mut tools = byob_tools::Registry::default();
        let exec = base_tools(&mut tools, home.path());
        config.tools = tools;
        config.policy = Some(Policy::ALLOW_ALL);
        config.paths = Some(Paths::at(home.path()));
        config.auto_title = false;
        config.plugins = Some(plugins_config(home.path(), exec));
        tune(&mut config);
        let engine = EngineHandle::spawn_with(config).unwrap();
        let mut c = engine.connect(Arc::new(|| {}));
        c.send(ClientMsg::hello("test"));
        let mut ext = None;
        loop {
            match recv(&mut c) {
                ServerMsg::Extensions(e) => ext = Some(*e),
                ServerMsg::Artifacts { .. } => break,
                _ => {}
            }
        }
        Self { _engine: engine, c, requests, ext, _home: home, _ws: ws_dir }
    }

    fn turn(&mut self, text: &str) -> byob_protocol::Entry {
        let (entry, seen) = turn(&mut self.c, text, |_, _| {});
        for m in seen {
            if let ServerMsg::Extensions(e) = m {
                self.ext = Some(*e);
            }
        }
        entry
    }

    fn requests(&self) -> Vec<serde_json::Value> {
        self.requests.lock().unwrap().clone()
    }
}

/// A new chat's first request ("hello") with `values` set and `switches` applied.
fn first_request(values: &BTreeMap<String, BTreeMap<String, String>>, switches: &[(&str, bool)]) -> Request {
    let mut app = App::new(vec![Reply::Text("hi")], |_| {});
    for (plugin, kv) in values {
        for (key, value) in kv {
            app.c.send(ClientMsg::SetPluginSetting { plugin: plugin.clone(), key: key.clone(), value: Some(value.clone()) });
        }
    }
    for (plugin, on) in switches {
        app.c.send(ClientMsg::SetPluginEnabled { plugin: (*plugin).to_owned(), scope: byob_protocol::ConfigScope::Global, enabled: Some(*on) });
    }
    app.turn("hello");
    let ext = app.ext.clone().unwrap();
    let reqs = app.requests();
    let req = &reqs[0];
    let specs: Vec<ToolSpec> = req["tools"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|t| ToolSpec {
                    name: t["function"]["name"].as_str().unwrap_or_default().to_owned(),
                    description: t["function"]["description"].as_str().unwrap_or_default().to_owned(),
                    parameters: t["function"]["parameters"].clone(),
                })
                .collect()
        })
        .unwrap_or_default();
    let owners = ext.plugins.iter().filter(|p| p.shadowed_by.is_none()).flat_map(|p| p.tools.iter().map(move |t| (t.clone(), p.id.clone()))).collect();
    let on = ext.plugins.iter().filter(|p| p.enabled && p.shadowed_by.is_none()).map(|p| p.id.clone()).collect();
    Request { system: system(req), tools_json: serde_json::to_string(&req["tools"]).unwrap_or_default(), specs, owners, on }
}

fn tok(s: &str) -> usize {
    estimate_tokens(s)
}

/// The per-plugin table of one configuration: (plugin, system prompt tokens it adds, its
/// tools' tokens native, prompt-tools mode, how many tools).
fn table(values: &BTreeMap<String, BTreeMap<String, String>>, switches: &[(&str, bool)]) -> (Request, Vec<(String, usize, usize, usize, usize)>) {
    let full = first_request(values, switches);
    let mut rows = Vec::new();
    let mut owners: Vec<String> = full.on.clone();
    owners.push("(byob)".into());
    for id in &owners {
        let dp = if id == "(byob)" {
            0
        } else {
            let mut sw = switches.to_vec();
            sw.retain(|(k, _)| k != id);
            sw.push((id.as_str(), false));
            tok(&full.system).saturating_sub(tok(&first_request(values, &sw).system))
        };
        let tools: Vec<&ToolSpec> = full.specs.iter().filter(|s| full.owners.get(&s.name).map_or("(byob)", String::as_str) == id).collect();
        let (n, p) = tools.iter().map(|s| full.tool_tokens(&s.name)).fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        if dp + n > 0 {
            rows.push((id.clone(), dp, n, p, tools.len()));
        }
    }
    rows.sort_by_key(|a| std::cmp::Reverse(a.1 + a.2));
    (full, rows)
}

#[test]
#[ignore = "prints the measurement; run with --ignored --nocapture"]
fn prompt_budget_report() {
    let all = accounts();
    let on: Vec<(&str, bool)> = all.keys().map(|k| (k.as_str(), true)).collect();
    let none = BTreeMap::new();
    for (label, values, switches) in [("defaults (fresh install)", &none, &[][..]), ("every account set up", &all, &on[..])] {
        let (full, rows) = table(values, switches);
        println!("\n## {label}\n");
        println!("| plugin | system prompt | tools (native) | tools (prompt mode) | tools |");
        println!("|---|---:|---:|---:|---:|");
        for (id, dp, n, p, c) in &rows {
            println!("| {id} | {dp} | {n} | {p} | {c} |");
        }
        let (native, prompt) = full.totals();
        println!(
            "\nfirst request: system prompt {} tok ({} chars); {} tools {} tok ({} chars). Total: native {native} tok, prompt-tools {prompt} tok",
            tok(&full.system),
            full.system.len(),
            full.specs.len(),
            tok(&full.tools_json),
            full.tools_json.len()
        );
        let mut per: Vec<(usize, &str)> = full.specs.iter().map(|s| (full.tool_tokens(&s.name).0, s.name.as_str())).collect();
        per.sort_by(|a, b| b.cmp(a));
        println!("biggest tools: {}", per.iter().take(25).map(|(t, n)| format!("{n} {t}")).collect::<Vec<_>>().join(", "));
        if std::env::var_os("SHOW_PROMPT").is_some() {
            println!("\n---- system prompt ----\n{}\n----", full.system);
        }
    }
}

/// Request `i`'s tool names.
fn names(req: &serde_json::Value) -> Vec<String> {
    crate::extensions_tests::tool_names(req)
}

/// The system prompt without its last paragraph (the date, which changes daily).
fn undated(system: &str) -> &str {
    system.rsplit_once("\n\nToday is ").map_or(system, |(head, _)| head)
}

/// Bloat can't creep back: a new chat's first request (system prompt and tool definitions)
/// stays under this many estimated tokens, natively and in prompt-tools mode, fresh and with
/// every account set up. It was ~16k (18.7k) before on-demand plugins; ~5.8k after.
const FIRST_REQUEST_BUDGET: usize = 6_500;

#[test]
fn a_new_chats_first_request_stays_under_budget() {
    let all = accounts();
    let on: Vec<(&str, bool)> = all.keys().map(|k| (k.as_str(), true)).collect();
    for (values, switches) in [(&BTreeMap::new(), &[][..]), (&all, &on[..])] {
        let r = first_request(values, switches);
        let (native, prompt) = r.totals();
        assert!(native <= FIRST_REQUEST_BUDGET && prompt <= FIRST_REQUEST_BUDGET, "native {native}, prompt-tools {prompt} tokens: over {FIRST_REQUEST_BUDGET}");
        // The plugins that wait are listed, with their tools' names, but not offered.
        for id in ["sheets", "charts", "appearance", "routines", "seitan", "help", "bench", "authoring"] {
            assert!(r.system.contains(&format!("\n- {id}: ")), "{id} isn't listed:\n{}", r.system);
        }
        for tool in ["create_sheet", "make_chart", "ui_fluid", "create_routine", "room_join", "byob_help", "bench", "make_tool"] {
            assert!(!r.specs.iter().any(|s| s.name == tool), "{tool} is offered before it's loaded");
        }
        assert!(r.specs.iter().any(|s| s.name == crate::lazy::TOOL));
    }
}

/// From one request to the next the system prompt and the tools stay the same, so the
/// server's cache of the prefix holds; loading an on-demand plugin only adds at the ends:
/// its tools after the others, its instructions before the date. The chat keeps it loaded.
#[test]
fn requests_keep_their_prefix_and_loading_only_adds_at_the_end() {
    let script = vec![
        Reply::Text("hi"),
        Reply::Text("hi again"),
        call(crate::lazy::TOOL, r#"{"name": "help"}"#),
        Reply::Text("I can look things up now"),
        Reply::Text("still here"),
    ];
    let mut app = App::new(script, |_| {});
    app.turn("hello");
    app.turn("how are you");
    let loaded = app.turn("How do I set this thing up?");
    assert!(crate::extensions_tests::step(&loaded, crate::lazy::TOOL).detail.starts_with("Loaded help."), "{:?}", loaded.steps);
    app.turn("thanks");
    let reqs = app.requests();
    assert_eq!(reqs.len(), 5);
    let (a, b, before, after, later) = (&reqs[0], &reqs[1], &reqs[2], &reqs[3], &reqs[4]);
    // Turn to turn: the same.
    assert_eq!(system(a), system(b));
    assert_eq!(a["tools"], b["tools"]);
    assert_eq!(system(b), system(before));
    assert_eq!(b["tools"], before["tools"]);
    // Loading: the tools before stay as they were, byob_help comes last.
    let (old, new) = (names(before), names(after));
    assert_eq!(&new[..old.len()], &old[..]);
    assert_eq!(&new[old.len()..], ["byob_help"]);
    assert_eq!(before["tools"].as_array().unwrap()[..], after["tools"].as_array().unwrap()[..old.len()]);
    // … and the system prompt only gains its instructions, before the date.
    let (old, new) = (system(before), system(after));
    assert!(new.starts_with(undated(&old)) && new.len() > old.len(), "{old}\n----\n{new}");
    assert!(undated(&new)[undated(&old).len()..].trim_start().starts_with("Loaded tools:\nFor questions about byob itself"), "{new}");
    // The next turn rebuilds the same request (worked out from the chat's steps).
    assert_eq!(system(after), system(later));
    assert_eq!(after["tools"], later["tools"]);
}

/// The user's words or files can load a plugin before the first request: no round trip
/// for the model, and the request is then as stable as any.
#[test]
fn a_phrase_loads_a_plugin_before_the_first_request() {
    let mut app = App::new(vec![Reply::Text("here it is"), Reply::Text("ok")], |_| {});
    app.turn("Make me a spreadsheet of fruit prices");
    app.turn("thanks");
    let reqs = app.requests();
    let tools = names(&reqs[0]);
    assert!(
        tools.ends_with(
            &["create_sheet", "describe_sheet", "read_cells", "write_cells", "fill", "edit_sheet", "format_cells", "chart_sheet"].map(str::to_owned)
        ),
        "{tools:?}"
    );
    assert!(system(&reqs[0]).contains("Loaded tools:\nSpreadsheets: "), "{}", system(&reqs[0]));
    assert_eq!(system(&reqs[0]), system(&reqs[1]), "it stays loaded");
    assert_eq!(reqs[0]["tools"], reqs[1]["tools"]);
}

/// In prompt-tools mode the tool section ends the system message: loading appends there too.
#[test]
fn prompt_tools_mode_appends_loaded_tools_at_the_end_of_the_tool_section() {
    let mut w = crate::scenarios::World::with(|c| c.adapt.tool_mode = crate::ToolMode::Prompt);
    w.model.says("<function_call>\n{\"name\": \"load_tools\", \"arguments\": {\"name\": \"charts\"}}\n</function_call>");
    w.model.says("ready");
    w.model.says("ok");
    let turn = w.send("get ready to draw some numbers");
    assert_eq!(turn.error, None);
    w.send("thanks");
    let reqs = w.model.requests();
    assert!(reqs.iter().all(|r| r.tools().is_empty()), "no native tools in prompt mode");
    let (before, after, later) = (reqs[0].system(), reqs[1].system(), reqs[2].system());
    let section = |s: &str| s.split_once("<tools>\n").map(|(_, t)| t.split_once("</tools>").map_or(t, |(t, _)| t).to_owned()).unwrap_or_default();
    let (old, new) = (section(before), section(after));
    assert!(!old.contains("\"make_chart\"") && new.starts_with(&old), "{new}");
    assert!(new[old.len()..].contains("\"name\":\"make_chart\""), "{new}");
    assert_eq!(after, later);
}

/// Any plugin can wait to be loaded (`"load": "on_demand"`): listed with its summary, its
/// tool and prompt line come when the model loads it.
#[test]
fn a_plugin_of_the_users_can_be_on_demand() {
    let script = vec![call(crate::lazy::TOOL, r#"{"name": "weather"}"#), call("forecast", "{}"), Reply::Text("sunny")];
    let h = crate::extensions_tests::harness(script, Some(Policy::ALLOW_ALL), |home, _| {
        let extra = serde_json::json!({"load": "on_demand", "summary": "the weather where you are", "prompt": "Weather: give temperatures in °C."});
        crate::extensions_tests::write_plugin(&home.join("plugins"), "weather", "forecast", "'sunny'", extra);
    });
    let (mut c, _) = crate::extensions_tests::hello(&h);
    let (entry, _) = turn(&mut c, "what's the weather?", |_, _| {});
    assert_eq!(crate::extensions_tests::step(&entry, "forecast").detail, "sunny");
    let reqs = h.requests.lock().unwrap().clone();
    let (first, next) = (system(&reqs[0]), system(&reqs[1]));
    assert!(first.contains("\n- weather: the weather where you are (forecast)") && !first.contains("°C"), "{first}");
    assert!(!names(&reqs[0]).contains(&"forecast".to_owned()));
    assert_eq!(names(&reqs[1]).last().map(String::as_str), Some("forecast"));
    assert!(next.contains("Loaded tools:\nWeather: give temperatures in °C."), "{next}");
}

/// Where two strings first differ (byte offset), if they do.
fn first_diff(a: &str, b: &str) -> Option<usize> {
    let n = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count();
    (n < a.len().max(b.len())).then_some(n)
}

/// A few characters of `s` around byte `at`, on one line.
fn around(s: &str, at: usize) -> String {
    let start = s.floor_char_boundary(at.saturating_sub(40));
    let end = s.ceil_char_boundary((at + 60).min(s.len()));
    s[start..end].replace('\n', "⏎")
}

/// How request `b` differs from the one before it, `a`: what the server's prefix cache loses.
fn prefix_report(a: &serde_json::Value, b: &serde_json::Value) -> String {
    let (sa, sb) = (system(a), system(b));
    if let Some(at) = first_diff(&sa, &sb) {
        return format!("SYSTEM PROMPT changed at byte {at}/{}: …{}…", sa.len(), around(&sb, at));
    }
    if a["tools"] != b["tools"] {
        return format!("TOOLS changed: {:?} → {:?}", names(a).len(), names(b).len());
    }
    let (ma, mb) = (a["messages"].as_array().cloned().unwrap_or_default(), b["messages"].as_array().cloned().unwrap_or_default());
    for (i, (x, y)) in ma.iter().zip(&mb).enumerate() {
        if x != y {
            let (tx, ty) = (x.to_string(), y.to_string());
            let at = first_diff(&tx, &ty).unwrap_or(0);
            return format!("message {i} ({}) changed: …{}… (was {} messages, now {})", y["role"], around(&ty, at), ma.len(), mb.len());
        }
    }
    format!("prefix kept ({} → {} messages)", ma.len(), mb.len())
}

/// A chat that makes and changes an artifact, saves a note and keeps a plan.
fn busy_chat() -> (App, Vec<usize>) {
    let script = vec![
        Reply::Text("hi"),
        call("create_artifact", r#"{"title": "Notes", "filename": "notes.md", "content": "a"}"#),
        Reply::Text("made"),
        Reply::Text("you're welcome"),
        call("remember", r#"{"text": "uses metric units", "scope": "workspace"}"#),
        Reply::Text("noted"),
        call("update_artifact", r#"{"id": "notes", "edits": [{"find": "a", "replace": "b"}]}"#),
        Reply::Text("changed"),
        call("update_plan", r#"{"steps": [{"text": "one", "status": "in_progress"}, {"text": "two", "status": "pending"}]}"#),
        Reply::Text("planned"),
        Reply::Text("ok"),
        Reply::Text("ok again"),
    ];
    let turns = ["hello", "make notes", "thanks", "remember I use metric", "change the notes", "plan it", "go on", "and on"];
    let mut app = App::new(script, |_| {});
    let mut starts = Vec::new();
    for t in turns {
        starts.push(app.requests().len());
        app.turn(t);
    }
    (app, starts)
}

/// Request `b` starts with request `a`'s messages, byte for byte.
fn extends(a: &serde_json::Value, b: &serde_json::Value) -> bool {
    let (ma, mb) = (a["messages"].as_array().cloned().unwrap_or_default(), b["messages"].as_array().cloned().unwrap_or_default());
    mb.len() >= ma.len() && mb[..ma.len()] == ma[..]
}

/// Over a chat that makes and changes an artifact, saves a note and keeps a plan, every
/// request starts with the same system prompt and tools, and with the messages it had
/// before: the next round of a turn with all of the round before, the next turn with all
/// of the turn before's first request (its tool calls aren't sent back, so the rounds after
/// that are the only bytes that go). What changed (the artifact list, the notes, the plan)
/// comes before the user's message when it changes, and stays there.
#[test]
fn a_busy_chat_keeps_every_requests_prefix() {
    let (app, starts) = busy_chat();
    let reqs = app.requests();
    for (i, w) in reqs.windows(2).enumerate() {
        assert_eq!(system(&w[0]), system(&w[1]), "request {} changed the system prompt: {}", i + 1, prefix_report(&w[0], &w[1]));
        assert_eq!(w[0]["tools"], w[1]["tools"], "request {} changed the tools", i + 1);
        if !starts.contains(&(i + 1)) {
            assert!(extends(&w[0], &w[1]), "round {} rewrote earlier messages: {}", i + 1, prefix_report(&w[0], &w[1]));
        }
    }
    for w in starts.windows(2) {
        let (a, b) = (&reqs[w[0]], &reqs[w[1]]);
        assert!(extends(a, b), "the turn at request {} rewrote earlier messages: {}", w[1], prefix_report(a, b));
    }
    // The state was told where it changed: notes on the turns after the artifact, the saved
    // note and the plan, none where nothing changed.
    let noted: Vec<bool> = starts.iter().map(|&i| crate::context::note_in(&crate::extensions_tests::last_user(&reqs[i])).is_some()).collect();
    assert_eq!(noted, [true, false, true, false, true, false, true, false], "first turn (empty notes), make notes, remember, plan");
    let after_plan = crate::extensions_tests::last_user(&reqs[starts[6]]);
    assert!(after_plan.contains("Artifacts in this chat") && after_plan.contains("uses metric units") && after_plan.contains("[>] one"), "{after_plan}");
}

/// A request as a chat template lays it out: the system prompt, the tools, the messages.
fn flat(r: &serde_json::Value) -> String {
    let msgs = r["messages"].as_array().cloned().unwrap_or_default();
    let rest: Vec<String> = msgs.iter().skip(1).map(serde_json::Value::to_string).collect();
    format!("{}\n{}\n{}", system(r), r["tools"], rest.join("\n"))
}

#[test]
#[ignore = "prints what changes between requests; run with --ignored --nocapture"]
fn prefix_stability_report() {
    let (app, _) = busy_chat();
    let reqs = app.requests();
    let (mut total, mut prefill) = (0, 0);
    for (i, w) in reqs.windows(2).enumerate() {
        let (a, b) = (flat(&w[0]), flat(&w[1]));
        let kept = b.floor_char_boundary(first_diff(&a, &b).unwrap_or(a.len().min(b.len())));
        // What the server must read: everything after the prefix its cache has.
        let fresh = tok(&b[kept..]);
        total += tok(&b);
        prefill += fresh;
        println!("{} → {}: {} tok, {fresh} to prefill; {}", i, i + 1, tok(&b), prefix_report(&w[0], &w[1]));
    }
    println!("{} requests: {total} tok after the first, {prefill} of them prefilled", reqs.len());
}

/// The note of the chat's state is kept with the message: after a restart the next request
/// still starts with the earlier one's bytes.
#[test]
fn the_state_note_survives_a_restart() {
    let mut w = crate::scenarios::World::new();
    w.model.calls("create_artifact", serde_json::json!({"title": "Notes", "filename": "notes.md", "content": "a"}));
    w.model.says("made");
    w.send("make notes");
    w.model.says("hi");
    w.send("and?");
    w.restart();
    w.model.says("ok");
    w.send("thanks");
    let reqs: Vec<serde_json::Value> = w.model.requests().into_iter().map(|r| r.0).collect();
    assert_eq!(reqs.len(), 4);
    assert!(crate::extensions_tests::last_user(&reqs[2]).contains("Artifacts in this chat"), "the turn after the artifact tells it");
    assert_eq!(system(&reqs[2]), system(&reqs[3]));
    assert!(extends(&reqs[2], &reqs[3]), "{}", prefix_report(&reqs[2], &reqs[3]));
}

use byob_types::config::PluginLoad;

/// Every on-demand plugin's tools and instructions are in `req`, and no list to load from.
fn sends_every_plugin(req: &serde_json::Value) {
    let (tools, prompt) = (names(req), system(req));
    for t in ["create_sheet", "make_chart", "ui_look", "create_routine", "room_join", "byob_help", "make_tool"] {
        assert!(tools.iter().any(|n| n == t), "{t} isn't offered: {tools:?}");
    }
    assert!(!tools.iter().any(|n| n == crate::lazy::TOOL) && !prompt.contains("More tools, loaded on demand"), "{prompt}");
    assert!(prompt.contains("Spreadsheets: for a .csv") && prompt.contains("For questions about byob itself"), "{prompt}");
}

/// `req` lists the on-demand plugins and offers none of their tools.
fn sends_the_list(req: &serde_json::Value) {
    let (tools, prompt) = (names(req), system(req));
    for t in ["create_sheet", "make_chart", "byob_help", "make_tool"] {
        assert!(!tools.iter().any(|n| n == t), "{t} is offered: {tools:?}");
    }
    assert!(tools.iter().any(|n| n == crate::lazy::TOOL) && prompt.contains("More tools, loaded on demand"), "{prompt}");
    assert!(!prompt.contains("Spreadsheets: for a .csv"), "{prompt}");
}

/// A saved model for the fake server, its Load plugins set to `mode`, as the default model.
fn with_model(app: &mut App, url: &str, mode: Option<PluginLoad>) {
    let p = byob_types::profile::Profile {
        id: "big".into(),
        name: "Big".into(),
        base_url: url.into(),
        model: "default".into(),
        load_plugins: mode,
        ..Default::default()
    };
    app.c.send(ClientMsg::CreateProfile { profile: p, api_key: None, assign: None, make_main: true });
}

/// Settings → Chats → Load plugins: "Always" sends every plugin's tools and instructions from
/// the first request; back at "When a chat needs them", the list again. It's saved.
#[test]
fn load_plugins_always_sends_every_plugin_and_when_needed_the_list() {
    let mut app = App::new(vec![Reply::Text("hi"), Reply::Text("hi")], |_| {});
    let loading = app.ext.as_ref().and_then(|e| e.loading.clone()).expect("the engine says how plugins load");
    assert_eq!((loading.mode, loading.model.is_none()), (PluginLoad::WhenNeeded, true));
    // What going up front costs: the engine's estimate from the real tools and prompt.
    assert!(loading.every > 3_000, "{loading:?}");
    assert!(loading.tokens.get("sheets").is_some_and(|n| *n > 500), "{loading:?}");
    sends_the_list(&{
        app.turn("hello");
        app.requests()[0].clone()
    });
    app.c.send(ClientMsg::SetPluginLoading { mode: PluginLoad::Always });
    app.c.send(ClientMsg::NewChat { workspace: None });
    app.turn("hello");
    sends_every_plugin(&app.requests()[1]);
    assert_eq!(app.ext.as_ref().and_then(|e| e.loading.as_ref()).map(|l| l.mode), Some(PluginLoad::Always));
    let saved = byob_store::Settings::load(&Paths::at(app._home.path()).settings()).value;
    assert_eq!(saved.load_plugins, Some(PluginLoad::Always));
    app.c.send(ClientMsg::SetPluginLoading { mode: PluginLoad::WhenNeeded });
    while !matches!(recv(&mut app.c), ServerMsg::Extensions(e) if e.loading.as_ref().is_some_and(|l| l.mode == PluginLoad::WhenNeeded)) {}
    let saved = byob_store::Settings::load(&Paths::at(app._home.path()).settings()).value;
    assert_eq!(saved.load_plugins, None, "the default isn't written down");
}

/// A plugin set to "Always load" goes with every request: its tools and instructions from
/// the first one, out of the list, which keeps the others.
#[test]
fn a_plugin_set_to_always_load_skips_the_load_step() {
    let mut app = App::new(vec![Reply::Text("hi")], |_| {});
    app.c.send(ClientMsg::SetAlwaysLoad { plugin: "sheets".into(), on: true });
    app.turn("hello");
    let req = &app.requests()[0];
    let (tools, prompt) = (names(req), system(req));
    assert!(tools.iter().any(|n| n == "create_sheet") && !tools.iter().any(|n| n == "make_chart"), "{tools:?}");
    assert!(prompt.contains("Spreadsheets: for a .csv"), "{prompt}");
    assert!(prompt.contains("More tools, loaded on demand") && prompt.contains("\n- charts: ") && !prompt.contains("\n- sheets: "), "{prompt}");
    let ext = app.ext.clone().unwrap();
    let sheets = ext.plugins.iter().find(|p| p.id == "sheets").unwrap();
    assert!(sheets.on_demand && sheets.always_load);
    assert!(ext.plugins.iter().find(|p| p.id == "charts").is_some_and(|p| p.on_demand && !p.always_load));
    assert!(ext.plugins.iter().find(|p| p.id == "artifacts").is_some_and(|p| !p.on_demand), "always loaded anyway");
    let saved = byob_store::Settings::load(&Paths::at(app._home.path()).settings()).value;
    assert_eq!(saved.always_load.iter().collect::<Vec<_>>(), ["sheets"]);
}

/// A saved model's own Load plugins beats Settings → Chats, either way; unset, it follows it.
#[test]
fn a_models_own_load_plugins_beats_the_global_one() {
    let script = vec![Reply::Text("hi"), Reply::Text("hi"), Reply::Text("hi")];
    let url = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let u = std::sync::Arc::clone(&url);
    let mut app = App::new(script, move |c| *u.lock().unwrap() = c.inference.base_url.clone());
    let url = url.lock().unwrap().clone();
    // Global: when needed; the model: every plugin up front.
    with_model(&mut app, &url, Some(PluginLoad::Always));
    app.turn("hello");
    sends_every_plugin(&app.requests()[0]);
    let loading = app.ext.as_ref().and_then(|e| e.loading.clone()).unwrap();
    assert_eq!((loading.mode, loading.effective()), (PluginLoad::WhenNeeded, PluginLoad::Always));
    assert_eq!(loading.model.map(|m| m.name), Some("Big".to_owned()));
    // Global: always; the model: only when needed.
    app.c.send(ClientMsg::SetPluginLoading { mode: PluginLoad::Always });
    let p = byob_types::profile::Profile {
        id: "big".into(),
        name: "Big".into(),
        base_url: url.clone(),
        model: "default".into(),
        load_plugins: Some(PluginLoad::WhenNeeded),
        ..Default::default()
    };
    app.c.send(ClientMsg::UpdateProfile { profile: p.clone(), api_key: None });
    app.c.send(ClientMsg::NewChat { workspace: None });
    app.turn("hello");
    sends_the_list(&app.requests()[1]);
    // The model as the Plugins page… as Settings → Chats says: always.
    app.c.send(ClientMsg::UpdateProfile { profile: byob_types::profile::Profile { load_plugins: None, ..p }, api_key: None });
    app.c.send(ClientMsg::NewChat { workspace: None });
    app.turn("hello");
    sends_every_plugin(&app.requests()[2]);
}

/// A model saved by the first build of the setting (`load_all_plugins: true`) still loads
/// every plugin up front.
#[test]
fn an_old_load_all_plugins_model_still_loads_every_plugin() {
    let mut app = App::new(vec![Reply::Text("hi")], |c| {
        let home = c.paths.clone().unwrap();
        let old = serde_json::json!({"profiles": {"big": {"name": "Big", "base_url": c.inference.base_url, "model": "default", "load_all_plugins": true}}});
        std::fs::write(home.settings(), old.to_string()).unwrap();
        // As the app does: profiles from settings.json.
        c.profiles = byob_store::Settings::load(&home.settings()).value.profiles;
    });
    app.c.send(ClientMsg::SetLevelProfile { scope: byob_protocol::ConfigScope::Global, profile: Some("big".into()) });
    app.turn("hello");
    sends_every_plugin(&app.requests()[0]);
}
