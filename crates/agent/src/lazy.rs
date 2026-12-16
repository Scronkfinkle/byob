//! On-demand plugins (manifest `"load": "on_demand"`): until a chat loads one, the system
//! prompt lists it in one line and its tools' schemas, prompt line and `system_prompt`
//! section stay out of the requests. `load_tools` (or a phrase in the user's message, a file
//! of one of its types, a call to one of its tools) loads it for the rest of the chat.
//!
//! Built so the request's prefix stays the same from one request to the next, which is what
//! llama.cpp and vLLM reuse their cache for:
//! - the list of on-demand plugins never changes within a chat (loaded ones stay listed);
//! - a loaded plugin's tools come after every other tool, in the order they were loaded, and
//!   its instructions in a section near the end of the system prompt;
//! - what is loaded is worked out from the chat's own steps ([`Catalog::loaded_from`]), so
//!   a chat sends the same tools from turn to turn without anything stored beside it.
//!
//! Loading changes the tools list, so the server reads the conversation again once (chat
//! templates put the tools before it); from then on the prefix is stable again.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use byob_protocol::{Entry, EntryRole, MediaRef, StepStatus};
use byob_tools::{Access, Tool, ToolContext, ToolOutput, ToolSpec};
use serde_json::{Value, json};

/// The tool that loads an on-demand plugin.
pub const TOOL: &str = "load_tools";
/// How a `load_tools` result (and so its step's detail) starts when it loaded something.
const LOADED: &str = "Loaded ";

/// A switched-on plugin whose prompt and tools wait until the chat loads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OnDemand {
    pub id: String,
    /// What it's for, one line.
    pub summary: String,
    /// Its tools (names as offered), in the manifest's order.
    pub tools: Vec<String>,
    /// Its prompt line and `system_prompt` section.
    pub instructions: String,
    /// `load_when` phrases (lowercase).
    pub phrases: Vec<String>,
    /// Suffixes of its artifact types (`.xlsx`): attaching such a file loads it.
    pub suffixes: Vec<String>,
}

impl OnDemand {
    /// From its manifest: its prompt line as the instructions so far; no tools yet.
    pub fn of(m: &byob_plugins::Manifest) -> Self {
        Self {
            id: m.id.clone(),
            summary: m.summary_line(),
            tools: Vec::new(),
            instructions: m.prompt.clone().unwrap_or_default(),
            phrases: m.load_when.iter().map(|w| w.to_lowercase()).collect(),
            suffixes: m.artifact_types.iter().flat_map(|t| t.suffixes.iter().flatten()).map(|s| s.to_lowercase()).collect(),
        }
    }
}

/// A chat's on-demand plugins, by id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Catalog(Vec<OnDemand>);

impl Catalog {
    pub fn new(mut plugins: Vec<OnDemand>) -> Self {
        plugins.sort_by(|a, b| a.id.cmp(&b.id));
        plugins.dedup_by(|a, b| a.id == b.id);
        Self(plugins)
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, id: &str) -> Option<&OnDemand> {
        self.0.iter().find(|p| p.id == id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &str> {
        self.0.iter().map(|p| p.id.as_str())
    }

    /// Without the tools `gone` (an incognito chat's): plugins left with none go too.
    pub fn without(&self, gone: impl Fn(&str) -> bool) -> Self {
        let plugins = self
            .0
            .iter()
            .filter_map(|p| {
                let tools: Vec<String> = p.tools.iter().filter(|t| !gone(t)).cloned().collect();
                (p.tools.is_empty() || !tools.is_empty()).then(|| OnDemand { tools, ..p.clone() })
            })
            .collect();
        Self(plugins)
    }

    /// The plugin a tool belongs to, if it waits to be loaded.
    pub fn owner(&self, tool: &str) -> Option<&str> {
        self.0.iter().find(|p| p.tools.iter().any(|t| t == tool)).map(|p| p.id.as_str())
    }

    /// `prompt` (a composition's plugin lines, with [`Self::index`] in it) and the catalog
    /// left when the plugins `up_front` picks don't wait to be loaded (Load plugins: always,
    /// or a plugin's "Always load"): their instructions join the plugin lines, before the
    /// list of the others (gone when none are left), and their tools go out like any other.
    pub fn up_front(&self, prompt: &str, up_front: impl Fn(&str) -> bool) -> (String, Self) {
        let (now, later): (Vec<OnDemand>, Vec<OnDemand>) = self.0.iter().cloned().partition(|p| up_front(&p.id));
        if now.is_empty() {
            return (prompt.to_owned(), self.clone());
        }
        let rest = Self(later);
        let (index, left) = (self.index(), rest.index());
        let mut parts: Vec<&str> = prompt.split("\n\n").filter(|p| index.is_empty() || *p != index).collect();
        parts.extend(now.iter().map(|p| p.instructions.trim()));
        parts.push(left.as_str());
        (parts.into_iter().filter(|p| !p.trim().is_empty()).collect::<Vec<_>>().join("\n\n"), rest)
    }

    /// Estimated tokens each plugin adds to a request when it goes up front (its tools in
    /// `specs`, the request's, and its instructions), by id; and what all of them together
    /// add, less the list they then don't need.
    pub fn costs(&self, specs: &[byob_llm::ToolSpec]) -> (BTreeMap<String, usize>, usize) {
        use byob_llm::budget::{estimate_tokens, estimate_tools_tokens};
        let each: BTreeMap<String, usize> = self
            .0
            .iter()
            .map(|p| {
                let tools: Vec<byob_llm::ToolSpec> = specs.iter().filter(|s| p.tools.contains(&s.name)).cloned().collect();
                let instructions = if p.instructions.trim().is_empty() { 0 } else { estimate_tokens(p.instructions.trim()) };
                (p.id.clone(), estimate_tools_tokens(&tools).saturating_add(instructions))
            })
            .collect();
        let all = each.values().fold(0usize, |a, b| a.saturating_add(*b)).saturating_sub(estimate_tokens(&self.index()));
        (each, all)
    }

    /// The system prompt's list of them (empty without any). The same whatever is loaded.
    pub fn index(&self) -> String {
        if self.0.is_empty() {
            return String::new();
        }
        let lines: Vec<String> = self
            .0
            .iter()
            .map(|p| if p.tools.is_empty() { format!("- {}: {}", p.id, p.summary) } else { format!("- {}: {} ({})", p.id, p.summary, p.tools.join(", ")) })
            .collect();
        format!(
            "More tools, loaded on demand. When a request needs one of these, first call {TOOL} with its name (e.g. {TOOL} {{\"name\": \"{}\"}}): its tools work from your next step and stay for the rest of the chat. Don't call them before loading. For a job one of these covers, load it rather than writing code for it.\n{}",
            self.0[0].id,
            lines.join("\n")
        )
    }

    /// The instructions of `loaded`, in order, as one system-prompt section (empty if none).
    pub fn instructions(&self, loaded: &[String]) -> String {
        let parts: Vec<String> =
            loaded.iter().filter_map(|id| self.get(id)).filter(|p| !p.instructions.trim().is_empty()).map(|p| p.instructions.trim().to_owned()).collect();
        if parts.is_empty() { String::new() } else { format!("Loaded tools:\n{}", parts.join("\n\n")) }
    }

    /// What `entries` loaded, in the order they did: the user's messages (as the model got
    /// them, `sent`: see [`Self::triggered`]), done `load_tools` steps and finished calls of
    /// an on-demand plugin's tools.
    pub fn loaded_from(&self, entries: &[Entry], sent: impl Fn(&Entry) -> Option<String>) -> Vec<String> {
        let mut out = Vec::new();
        for e in entries {
            if e.role == EntryRole::User {
                let text = sent(e).unwrap_or_else(|| e.content.clone());
                // Not the chat-state note byob put before it: the user's words.
                for id in self.triggered(crate::context::without_note(&text), &e.attachments) {
                    self.add(&mut out, &id);
                }
            }
            for step in &e.steps {
                self.step(&mut out, step);
            }
        }
        out
    }

    /// What a step loaded.
    fn step(&self, out: &mut Vec<String>, step: &byob_protocol::Step) {
        if step.tool == TOOL {
            if step.status == StepStatus::Done {
                for id in loaded_ids(&step.detail) {
                    self.add(out, id);
                }
            }
        } else if let Some(id) = self.owner(&step.tool).filter(|_| matches!(step.status, StepStatus::Done | StepStatus::Failed | StepStatus::Denied)) {
            // A call of one of its tools loaded it, whatever came of the call.
            self.add(out, id);
        }
    }

    /// Add `id` to `loaded` if it is one of these and isn't there yet.
    pub fn add(&self, loaded: &mut Vec<String>, id: &str) -> bool {
        if self.get(id).is_none() || loaded.iter().any(|l| l == id) {
            return false;
        }
        loaded.push(id.to_owned());
        true
    }

    /// Plugins the user's message calls for before the model sees it: one of its phrases
    /// (whole words, any case), or an attached file of one of its types.
    pub fn triggered(&self, text: &str, attached: &[MediaRef]) -> Vec<String> {
        let lower = text.to_lowercase();
        self.0
            .iter()
            .filter(|p| {
                p.phrases.iter().any(|w| contains_word(&lower, w))
                    || attached.iter().any(|a| {
                        let name = a.path.to_lowercase();
                        p.suffixes.iter().any(|s| name.ends_with(s.as_str()))
                    })
            })
            .map(|p| p.id.clone())
            .collect()
    }

    /// A request's tools: those that don't wait for loading as they are, then the loaded
    /// plugins' tools in load order.
    pub fn specs(&self, mut all: Vec<byob_llm::ToolSpec>, loaded: &[String]) -> Vec<byob_llm::ToolSpec> {
        let mut later: BTreeMap<String, byob_llm::ToolSpec> = BTreeMap::new();
        all.retain(|s| match self.owner(&s.name) {
            Some(_) => {
                later.insert(s.name.clone(), s.clone());
                false
            }
            None => true,
        });
        for p in loaded.iter().filter_map(|id| self.get(id)) {
            all.extend(p.tools.iter().filter_map(|t| later.remove(t)));
        }
        all
    }

    /// Plugins `name` may mean: an id, a tool of one, or a name any case, several by commas.
    fn resolve(&self, name: &str) -> (Vec<String>, Vec<String>) {
        let mut found = Vec::new();
        let mut unknown = Vec::new();
        for part in name.split([',', ' ']).map(str::trim).filter(|p| !p.is_empty()) {
            let key = part.to_lowercase();
            let id = self.get(&key).map(|p| p.id.clone()).or_else(|| self.owner(part).map(str::to_owned));
            match id {
                Some(id) if !found.contains(&id) => found.push(id),
                Some(_) => {}
                None => unknown.push(part.to_owned()),
            }
        }
        (found, unknown)
    }
}

/// The ids a `load_tools` step's detail says it loaded (`Loaded a, b. …`).
fn loaded_ids(detail: &str) -> Vec<&str> {
    let Some(rest) = detail.strip_prefix(LOADED) else { return Vec::new() };
    let list = rest.split('.').next().unwrap_or_default();
    list.split(',').map(str::trim).filter(|id| byob_plugins::manifest::plugin_id_ok(id)).collect()
}

/// `word` in `text` (both lowercase) with no letter or digit right before or after it
/// (where `word` itself starts or ends with one).
fn contains_word(text: &str, word: &str) -> bool {
    if word.is_empty() {
        return false;
    }
    let edge = |c: Option<char>| c.is_none_or(|c| !c.is_alphanumeric());
    let starts_alnum = word.chars().next().is_some_and(char::is_alphanumeric);
    let ends_alnum = word.chars().last().is_some_and(char::is_alphanumeric);
    let mut from = 0;
    while let Some(i) = text.get(from..).and_then(|t| t.find(word)).map(|i| i + from) {
        let end = i + word.len();
        let before = text.get(..i).and_then(|t| t.chars().next_back());
        let after = text.get(end..).and_then(|t| t.chars().next());
        if (!starts_alnum || edge(before)) && (!ends_alnum || edge(after)) {
            return true;
        }
        from = i + word.chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// What a turn has loaded, shared by the turn and its `load_tools`.
#[derive(Debug, Default)]
pub struct Loaded {
    pub catalog: Catalog,
    ids: Mutex<Vec<String>>,
}

impl Loaded {
    pub fn new(catalog: Catalog, ids: Vec<String>) -> Arc<Self> {
        Arc::new(Self { catalog, ids: Mutex::new(ids) })
    }

    pub fn ids(&self) -> Vec<String> {
        self.ids.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Load `id`; whether it wasn't loaded before.
    pub fn load(&self, id: &str) -> bool {
        let mut ids = self.ids.lock().unwrap_or_else(PoisonError::into_inner);
        self.catalog.add(&mut ids, id)
    }

    /// Whether `tool` waits for its plugin to be loaded.
    pub fn waiting(&self, tool: &str) -> Option<String> {
        let id = self.catalog.owner(tool)?;
        (!self.ids().iter().any(|l| l == id)).then(|| id.to_owned())
    }
}

/// `load_tools {"name": "sheets"}`.
pub struct LoadTools(pub Arc<Loaded>);

impl Tool for LoadTools {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: TOOL.into(),
            description: "Load a tool set from the system prompt's list of tools loaded on demand, by name (e.g. \"sheets\"; several separated by commas). Its tools can be called from your next step on, for the rest of the chat, and you get its instructions.".into(),
            parameters: json!({
                "type": "object",
                "properties": {"name": {"type": "string", "description": "The tool set's name from the list."}},
                "required": ["name"]
            }),
        }
    }

    fn title(&self, args: &Value) -> String {
        let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() { "Loaded tools".into() } else { format!("Loaded {name} tools") }
    }

    fn pending_title(&self, args: &Value) -> String {
        let name = args.get("name").and_then(Value::as_str).unwrap_or("").trim();
        if name.is_empty() { "Load tools".into() } else { format!("Load {name} tools") }
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Read
    }

    fn run(&self, args: &Value, _ctx: &ToolContext<'_>) -> ToolOutput {
        let name = args.get("name").map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned)).unwrap_or_default();
        let catalog = &self.0.catalog;
        let (found, unknown) = catalog.resolve(&name);
        let mut out = String::new();
        if !found.is_empty() {
            for id in &found {
                self.0.load(id);
            }
            out.push_str(&format!("{LOADED}{}.", found.join(", ")));
            for p in found.iter().filter_map(|id| catalog.get(id)) {
                if !p.tools.is_empty() {
                    out.push_str(&format!("\n\n{}: these tools work from your next step: {}.", p.id, p.tools.join(", ")));
                }
                if !p.instructions.trim().is_empty() {
                    out.push_str(&format!("\n{}", p.instructions.trim()));
                }
            }
        }
        if !unknown.is_empty() || found.is_empty() {
            let names: Vec<&str> = catalog.ids().collect();
            let what = if unknown.is_empty() { "nothing named".to_owned() } else { format!("no tool set called {}", unknown.join(", ")) };
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(&format!("There is {what}. The ones to load: {}.", names.join(", ")));
            if found.is_empty() {
                return ToolOutput::err(out);
            }
        }
        ToolOutput::ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(id: &str, tools: &[&str]) -> OnDemand {
        OnDemand {
            id: id.into(),
            summary: format!("the {id} plugin"),
            tools: tools.iter().map(|t| (*t).to_owned()).collect(),
            instructions: format!("How to use {id}."),
            phrases: vec![],
            suffixes: vec![],
        }
    }

    fn spec(name: &str) -> byob_llm::ToolSpec {
        byob_llm::ToolSpec { name: name.into(), description: String::new(), parameters: json!({}) }
    }

    #[test]
    fn loaded_tools_go_last_in_load_order_and_the_rest_keep_theirs() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet", "fill"]), plugin("charts", &["make_chart"])]);
        let all: Vec<_> = ["create_sheet", "fill", "make_chart", "read_file", "write_file"].iter().map(|n| spec(n)).collect();
        let names = |loaded: &[&str]| -> Vec<String> {
            c.specs(all.clone(), &loaded.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()).into_iter().map(|s| s.name).collect()
        };
        assert_eq!(names(&[]), ["read_file", "write_file"]);
        assert_eq!(names(&["charts"]), ["read_file", "write_file", "make_chart"]);
        assert_eq!(names(&["charts", "sheets"]), ["read_file", "write_file", "make_chart", "create_sheet", "fill"]);
    }

    #[test]
    fn the_index_is_the_same_whatever_is_loaded() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("help", &[])]);
        let index = c.index();
        assert!(index.contains("- help: the help plugin\n- sheets: the sheets plugin (create_sheet)"), "{index}");
        assert!(Catalog::default().index().is_empty());
        assert_eq!(c.instructions(&["sheets".into(), "nope".into()]), "Loaded tools:\nHow to use sheets.");
        assert_eq!(c.instructions(&[]), "");
    }

    #[test]
    fn up_front_drops_the_list_and_adds_every_instruction() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("help", &[])]);
        let prompt = format!("Math: LaTeX.\n\nSkills: none\n\n{}", c.index());
        let (all, left) = c.up_front(&prompt, |_| true);
        assert_eq!(all, "Math: LaTeX.\n\nSkills: none\n\nHow to use help.\n\nHow to use sheets.");
        assert!(left.is_empty());
        assert_eq!(Catalog::default().up_front("a\n\nb", |_| true), ("a\n\nb".to_owned(), Catalog::default()));
        // None picked: as it was.
        assert_eq!(c.up_front(&prompt, |_| false), (prompt.clone(), c.clone()));
    }

    /// A plugin set to always load: its instructions go in, the list keeps the others.
    #[test]
    fn up_front_takes_one_and_lists_the_rest() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("charts", &["make_chart"])]);
        let prompt = format!("Math: LaTeX.\n\n{}", c.index());
        let (lines, left) = c.up_front(&prompt, |id| id == "sheets");
        assert_eq!(left.ids().collect::<Vec<_>>(), ["charts"]);
        assert_eq!(lines, format!("Math: LaTeX.\n\nHow to use sheets.\n\n{}", left.index()));
        assert!(!lines.contains("- sheets:"));
        // Its tools no longer wait.
        let all = vec![spec("create_sheet"), spec("make_chart"), spec("read_file")];
        let names: Vec<String> = left.specs(all, &[]).into_iter().map(|s| s.name).collect();
        assert_eq!(names, ["create_sheet", "read_file"]);
    }

    #[test]
    fn costs_count_tools_and_instructions_per_plugin() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("help", &[])]);
        let big = byob_llm::ToolSpec { name: "create_sheet".into(), description: "x".repeat(700), parameters: json!({}) };
        let (each, all) = c.costs(&[big, spec("read_file")]);
        assert!(each["sheets"] > 200 && each["sheets"] > each["help"], "{each:?}");
        assert_eq!(each["help"], byob_llm::budget::estimate_tokens("How to use help."));
        assert!(all < each["sheets"] + each["help"], "less the list: {all}");
        assert_eq!(Catalog::default().costs(&[]), (BTreeMap::new(), 0));
    }

    #[test]
    fn loads_are_read_back_from_the_steps() {
        let c = Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("charts", &["make_chart"]), plugin("mail", &["mail_send"])]);
        let step = |tool: &str, detail: &str, status: &str| json!({"id": 1, "tool": tool, "title": "", "access": "read", "status": status, "detail": detail});
        let e: Entry = serde_json::from_value(json!({
            "id": 2, "role": "assistant", "content": "", "reasoning": "", "done": true, "error": null, "stats": null,
            "steps": [
                step(TOOL, "Loaded charts, sheets. charts: these tools…", "done"),
                step("make_chart", "ok", "done"),
                step(TOOL, "There is no tool set called x.", "done"),
                step("mail_send", "", "failed"),
                step(TOOL, "Loaded mail.", "failed"),
            ]
        }))
        .unwrap();
        assert_eq!(c.loaded_from(&[e], |_| None), ["charts", "sheets", "mail"]);
    }

    #[test]
    fn phrases_match_whole_words_and_files_by_suffix() {
        let mut sheets = plugin("sheets", &[]);
        sheets.phrases = vec!["spreadsheet".into(), ".csv".into()];
        sheets.suffixes = vec![".xlsx".into()];
        let mut seitan = plugin("seitan", &[]);
        seitan.phrases = vec!["seitan.chat/".into()];
        let c = Catalog::new(vec![sheets, seitan]);
        assert_eq!(c.triggered("Make me a Spreadsheet of costs", &[]), ["sheets"]);
        assert!(c.triggered("spreadsheets", &[]).is_empty(), "whole words only");
        assert_eq!(c.triggered("open data.csv please", &[]), ["sheets"]);
        assert_eq!(c.triggered("join https://seitan.chat/i#abc", &[]), ["seitan"]);
        assert_eq!(c.triggered("look", &[MediaRef::new("uploads/Budget.XLSX", 1)]), ["sheets"]);
        assert!(c.triggered("nothing here", &[MediaRef::new("a.png", 1)]).is_empty());
    }

    /// byob's own on-demand plugins, from their manifests.
    fn bundled() -> Catalog {
        use byob_plugins::manifest::{Load, ParseOptions, parse_manifest_str};
        let plugins = byob_bundled::plugins()
            .into_iter()
            .filter_map(|(_, files)| {
                let text = files.iter().find(|(p, _)| *p == byob_plugins::MANIFEST).map(|(_, t)| *t)?;
                let m = parse_manifest_str(text, ParseOptions { builtin: true, file: None }).ok()?;
                (m.load == Load::OnDemand).then(|| OnDemand::of(&m))
            })
            .collect();
        Catalog::new(plugins)
    }

    /// The bundled triggers fire only on what can't mean anything else: an everyday message
    /// that merely brushes a plugin's subject loads nothing (the model still can, with
    /// load_tools, from the list).
    #[test]
    fn bundled_triggers_skip_everyday_words() {
        let c = bundled();
        assert!(c.get("sheets").is_some() && c.get("seitan").is_some(), "{c:?}");
        for text in [
            "can you plot my week?",
            "check my mail later",
            "what is byob?",
            "I had seitan for lunch",
            "what's the theme of this poem?",
            "remind me what we said about the routine",
            "graph theory homework",
            "is there an email address on that page?",
            "chart a course to Lisbon",
            "set up a meeting agenda",
        ] {
            assert!(c.triggered(text, &[]).is_empty(), "{text:?} loaded {:?}", c.triggered(text, &[]));
        }
        let attach = |name: &str| vec![MediaRef::new(name, 1)];
        assert_eq!(c.triggered("what's in here?", &attach("uploads/Budget 2027.xlsx")), ["sheets"]);
        assert_eq!(c.triggered("look", &attach("export.csv")), ["sheets"]);
        assert_eq!(c.triggered("join https://seitan.chat/i#k3Jx9 please", &[]), ["seitan"]);
        assert_eq!(c.triggered("Make me a spreadsheet of fruit prices", &[]), ["sheets"]);
        assert_eq!(c.triggered("switch to dark mode", &[]), ["appearance"]);
    }

    #[test]
    fn load_tools_takes_ids_tool_names_and_lists_on_a_miss() {
        let loaded = Loaded::new(Catalog::new(vec![plugin("sheets", &["create_sheet"]), plugin("charts", &["make_chart"])]), vec![]);
        let tool = LoadTools(Arc::clone(&loaded));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let ctx = ToolContext::new(std::path::Path::new("."), &cancel);
        let out = tool.run(&json!({"name": "Sheets, make_chart"}), &ctx);
        assert!(!out.failed, "{}", out.text);
        assert!(out.text.starts_with("Loaded sheets, charts."), "{}", out.text);
        assert!(out.text.contains("How to use sheets."));
        assert_eq!(loaded.ids(), ["sheets", "charts"]);
        assert_eq!(loaded_ids(&out.text), ["sheets", "charts"]);
        let out = tool.run(&json!({"name": "mail"}), &ctx);
        assert!(out.failed && out.text.contains("charts, sheets"), "{}", out.text);
        assert_eq!(loaded.waiting("create_sheet"), None);
    }
}
