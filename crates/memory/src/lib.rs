//! byob's memory: the bundled `memory` plugin's backend, in-process. Memory is plain Markdown
//! the user can read and edit in any editor:
//!
//! - `<config>/memory.md`: notes for every chat (byob's config folder);
//! - `<workspace>/.byob/memory.md`: notes for one workspace;
//! - `<config>/companions/<id>/memory.md`: what one companion learned (kept outside its
//!   project, so its notes never land in a user's repository).
//!
//! Each `- ` line is one note; anything else in the files (headings, prose) is kept as it is.
//! A `before_prompt` hook puts the start of the global and workspace files ([`PROMPT_CAP`]
//! bytes each) into the system prompt; in a companion's turn (the request carries `actor`) a
//! second, later one adds its own notes ([`COMPANION_SECTION`], the newest [`PROMPT_CAP`]
//! bytes). `remember(text, scope?)` adds a note and `forget(text, scope?)` removes one (by its
//! text, a unique part of it, or its number); in a companion's turn both use its memory unless
//! told otherwise, and a `before_tool_call` hook lets them run there without asking (the
//! global and workspace files still ask where the turn's rules say so). A pane shows and edits
//! the files.
//!
//! The plugin's manifest (`crates/bundled/plugins/memory`) names it with `"backend":
//! {"native": "memory"}`; the app registers [`factory`] under [`ID`].
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

use std::path::{Path, PathBuf};
use std::sync::Arc;

use byob_plugins::native::{NativeBackend, NativeFactory, Outbox};
use serde_json::{Value, json};

/// The id manifests name (`"backend": {"native": "memory"}`).
pub const ID: &str = "memory";
/// The tools it serves, in the manifest's order.
pub const TOOLS: [&str; 2] = ["remember", "forget"];
/// The pane it draws.
pub const VIEW: &str = "memory";
/// Most bytes of each file that go into the system prompt.
pub const PROMPT_CAP: usize = 4096;
/// Largest memory file `remember` still adds to.
pub const MAX_FILE: usize = 64 * 1024;
/// Longest note (characters).
pub const MAX_NOTE_CHARS: usize = 500;
/// The workspace file, relative to the workspace.
pub const WORKSPACE_FILE: &str = ".byob/memory.md";
/// The system-prompt section of the global and workspace files.
pub const SECTION: &str = "memory";
/// The system-prompt section of a companion's own notes (its turns only).
pub const COMPANION_SECTION: &str = "companion_memory";
/// The heading of a companion's notes in its system prompt.
pub const LEARNED: &str = "What you've learned:";

const HEADING: &str = "# Memory";
const INTRO: &str = "Notes byob keeps across chats. Edit freely: each \"- \" line is one note.";
const COMPANION_INTRO: &str =
    "What this companion learned (from feedback and its work). Edit freely: each \"- \" line is one note. Notes never change what it may do.";

/// Which file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    /// Every chat (`<config>/memory.md`).
    Global,
    /// One workspace (`<workspace>/.byob/memory.md`).
    Workspace,
    /// One companion's own notes (`<config>/companions/<id>/memory.md`).
    Companion(String),
}

/// Whether `id` is a companion id byob makes (`[a-z0-9-]`, so a path part that stays put).
pub fn companion_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && !id.starts_with('-') && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

impl Scope {
    /// A tool's `scope`, in a turn of companion `actor` (if any). `companion` is its own
    /// memory, refused outside a companion's turn.
    pub fn parse(s: Option<&str>, actor: Option<&str>) -> Result<Option<Self>, String> {
        match s.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            None | Some("") => Ok(None),
            Some("global" | "user" | "me" | "everywhere" | "all") => Ok(Some(Self::Global)),
            Some("workspace" | "project" | "local" | "here") => Ok(Some(Self::Workspace)),
            Some("companion" | "mine" | "own" | "self" | "learned") => match actor {
                Some(a) => Ok(Some(Self::Companion(a.to_owned()))),
                None => Err("scope \"companion\" only works in a companion's own turn; use \"global\" or \"workspace\"".into()),
            },
            Some(other) => Err(format!("scope must be \"global\", \"workspace\" or (in a companion's turn) \"companion\", not {other:?}")),
        }
    }

    /// Where `remember` writes without a scope: the companion's own memory in its turn, else
    /// the global file.
    pub fn default_for(actor: Option<&str>) -> Self {
        actor.map_or(Self::Global, |a| Self::Companion(a.to_owned()))
    }

    fn label(&self) -> &'static str {
        match self {
            Self::Global => "global",
            Self::Workspace => "workspace",
            Self::Companion(_) => "companion",
        }
    }
}

/// Where the files are.
#[derive(Debug, Clone, Default)]
pub struct Files {
    /// byob's config folder (`None`: there is no global or companion memory).
    pub config: Option<PathBuf>,
    /// The workspace in question (`None`: no workspace memory).
    pub workspace: Option<PathBuf>,
    /// The companion whose turn (or chat) this is (`None`: nobody's).
    pub companion: Option<String>,
}

impl Files {
    pub fn path(&self, scope: &Scope) -> Option<PathBuf> {
        match scope {
            Scope::Global => self.config.as_ref().map(|c| c.join("memory.md")),
            Scope::Workspace => self.workspace.as_ref().map(|w| w.join(WORKSPACE_FILE)),
            Scope::Companion(id) => self.config.as_ref().filter(|_| companion_id_ok(id)).map(|c| companion_file(c, id)),
        }
    }

    fn need(&self, scope: &Scope) -> Result<PathBuf, String> {
        self.path(scope).ok_or_else(|| match scope {
            Scope::Global => "there is no config folder for global memory; use scope \"workspace\"".to_owned(),
            Scope::Workspace => "this chat has no workspace; use scope \"global\"".to_owned(),
            Scope::Companion(_) => "there is no config folder for a companion's memory".to_owned(),
        })
    }

    /// The files `forget` searches without a scope: a companion's own in its turn, else the
    /// global and workspace files.
    fn default_scopes(&self) -> Vec<Scope> {
        if let Some(c) = &self.companion {
            return vec![Scope::Companion(c.clone())];
        }
        [Scope::Global, Scope::Workspace].into_iter().filter(|s| self.path(s).is_some()).collect()
    }
}

/// Companion `id`'s memory file in config folder `config`.
pub fn companion_file(config: &Path, id: &str) -> PathBuf {
    config.join("companions").join(id).join("memory.md")
}

/// The notes of a file: (line index, text) of each `- ` / `* ` line.
fn notes(text: &str) -> Vec<(usize, String)> {
    text.lines()
        .enumerate()
        .filter_map(|(i, l)| {
            let t = l.trim_start();
            let rest = t.strip_prefix("- ").or_else(|| t.strip_prefix("* "))?;
            let rest = rest.trim();
            (!rest.is_empty()).then(|| (i, rest.to_owned()))
        })
        .collect()
}

/// The notes of a memory file's text, in order.
pub fn note_texts(text: &str) -> Vec<String> {
    notes(text).into_iter().map(|(_, n)| n).collect()
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Write `text` to `path` (via a temporary file, so a crash never leaves half a file).
fn write(path: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("can't make {}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("md.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("can't write {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| format!("can't write {}: {e}", path.display()))
}

/// `text` on one line, at most [`MAX_NOTE_CHARS`].
fn one_line(text: &str) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let joined = joined.trim_start_matches(['-', '*', ' ']).to_owned();
    match joined.char_indices().nth(MAX_NOTE_CHARS) {
        Some((i, _)) => joined[..i].to_owned(),
        None => joined,
    }
}

fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase().trim_end_matches(['.', '!']).to_owned()
}

/// Add note `text` to the file of `scope`.
pub fn remember(files: &Files, scope: &Scope, text: &str) -> Result<String, String> {
    let note = one_line(text);
    if note.is_empty() {
        return Err("`text` is empty: say what to remember".into());
    }
    let path = files.need(scope)?;
    let mut body = read(&path);
    if notes(&body).iter().any(|(_, n)| norm(n) == norm(&note)) {
        return Ok(format!("Already remembered ({}).", scope.label()));
    }
    if body.len() > MAX_FILE {
        return Err(format!("{} memory is full ({} KB); forget old notes first", scope.label(), MAX_FILE / 1024));
    }
    if body.trim().is_empty() {
        let intro = if matches!(scope, Scope::Companion(_)) { COMPANION_INTRO } else { INTRO };
        body = format!("{HEADING}\n\n{intro}\n\n");
    } else if !body.ends_with('\n') {
        body.push('\n');
    }
    body.push_str("- ");
    body.push_str(&note);
    body.push('\n');
    write(&path, &body)?;
    let mut msg = format!("Remembered ({}).", scope.label());
    if body.len() > PROMPT_CAP {
        let part = if matches!(scope, Scope::Companion(_)) { "its newest notes reach" } else { "only its start reaches" };
        msg.push_str(&format!(" That memory is over {} KB now, so {part} the prompt: forget notes that no longer matter.", PROMPT_CAP / 1024));
    }
    Ok(msg)
}

/// Remove the notes at `lines` (line indices) from `path`.
fn drop_lines(path: &Path, lines: &[usize]) -> Result<(), String> {
    let body = read(path);
    let mut out: String = body.lines().enumerate().filter(|(i, _)| !lines.contains(i)).map(|(_, l)| format!("{l}\n")).collect();
    if !body.ends_with('\n') && out.ends_with('\n') {
        out.pop();
    }
    write(path, &out)
}

/// Remove a note: `query` is its text, a unique part of it, or its number (`3`, `#3`) in the
/// file of `scope`. Without a scope the companion's own file is searched in its turn, else
/// both the global and the workspace file.
pub fn forget(files: &Files, scope: Option<&Scope>, query: &str) -> Result<String, String> {
    let q = query.trim();
    if q.is_empty() {
        return Err("`text` is empty: say which note to forget".into());
    }
    let scopes: Vec<Scope> = match scope {
        Some(s) => {
            files.need(s)?;
            vec![s.clone()]
        }
        None => files.default_scopes(),
    };
    if let Ok(n) = q.trim_start_matches('#').parse::<usize>() {
        let [s] = &scopes[..] else { return Err("give the scope with a note's number, or forget it by its text".into()) };
        let path = files.need(s)?;
        let all = notes(&read(&path));
        let Some((line, text)) = n.checked_sub(1).and_then(|i| all.get(i)) else {
            return Err(format!("{} memory has {} notes; there is no note {n}", s.label(), all.len()));
        };
        drop_lines(&path, &[*line])?;
        return Ok(format!("Forgot ({}): {text}", s.label()));
    }
    let want = norm(q);
    let mut exact: Vec<(usize, usize, String)> = Vec::new();
    let mut part: Vec<(usize, usize, String)> = Vec::new();
    for (si, s) in scopes.iter().enumerate() {
        let Some(path) = files.path(s) else { continue };
        for (line, text) in notes(&read(&path)) {
            let n = norm(&text);
            if n == want {
                exact.push((si, line, text));
            } else if n.contains(&want) {
                part.push((si, line, text));
            }
        }
    }
    let hits = if exact.is_empty() { part } else { exact };
    let label = |si: usize| scopes.get(si).map_or("", Scope::label);
    match hits.len() {
        0 => Err(format!("no note matches {q:?}")),
        1 => {
            let (si, line, text) = &hits[0];
            let s = scopes.get(*si).ok_or("no such scope")?;
            drop_lines(&files.need(s)?, &[*line])?;
            Ok(format!("Forgot ({}): {text}", label(*si)))
        }
        _ if hits.iter().all(|h| norm(&h.2) == norm(&hits[0].2)) => {
            for (si, s) in scopes.iter().enumerate() {
                let lines: Vec<usize> = hits.iter().filter(|h| h.0 == si).map(|h| h.1).collect();
                if !lines.is_empty() {
                    drop_lines(&files.need(s)?, &lines)?;
                }
            }
            Ok(format!("Forgot: {}", hits[0].2))
        }
        n => {
            let list: Vec<String> = hits.iter().take(5).map(|h| format!("- {} ({})", h.2, label(h.0))).collect();
            Err(format!("{q:?} matches {n} notes; give more of the text:\n{}", list.join("\n")))
        }
    }
}

/// A memory file's lines without byob's heading and intro.
fn body_lines(text: &str) -> String {
    let mut body: Vec<&str> = text.lines().collect();
    if body.first().is_some_and(|l| l.trim() == HEADING) {
        body.remove(0);
    }
    body.retain(|l| l.trim() != INTRO && l.trim() != COMPANION_INTRO);
    body.join("\n").trim().to_owned()
}

/// The part of a memory file for the prompt: without byob's heading and intro, at most
/// [`PROMPT_CAP`] bytes from its start.
fn prompt_body(text: &str) -> String {
    let body = body_lines(text);
    if body.len() <= PROMPT_CAP {
        return body;
    }
    let mut cut = PROMPT_CAP;
    while !body.is_char_boundary(cut) {
        cut -= 1;
    }
    let head = &body[..cut];
    let head = head.rfind('\n').map_or(head, |i| &head[..i]);
    format!("{head}\n(… more notes not shown)")
}

/// The part of a companion's memory for the prompt: at most [`PROMPT_CAP`] bytes from its
/// end, so the newest notes win.
fn prompt_tail(text: &str) -> String {
    let body = body_lines(text);
    if body.len() <= PROMPT_CAP {
        return body;
    }
    let mut cut = body.len().saturating_sub(PROMPT_CAP);
    while !body.is_char_boundary(cut) {
        cut += 1;
    }
    let tail = &body[cut..];
    // From the first whole line (a line cut in two is left out).
    let tail = if body[..cut].ends_with('\n') { tail } else { tail.find('\n').map_or("", |i| &tail[i + 1..]) };
    format!("(… older notes not shown)\n{tail}")
}

/// The system-prompt section of the global and workspace files.
pub fn prompt(files: &Files) -> String {
    let mut out = String::from(
        "Memory: notes kept across chats (the user can edit them too). When the user states a lasting preference or fact, save it with remember (scope \"workspace\" if it's only about this project); not task details or secrets. forget removes a wrong or outdated note.",
    );
    let global = files.path(&Scope::Global).map(|p| prompt_body(&read(&p))).unwrap_or_default();
    let ws = files.path(&Scope::Workspace).map(|p| prompt_body(&read(&p))).unwrap_or_default();
    if global.is_empty() && ws.is_empty() {
        out.push_str(" Nothing is saved yet.");
    }
    if !global.is_empty() {
        out.push_str("\nEverywhere:\n");
        out.push_str(&global);
    }
    if !ws.is_empty() {
        out.push_str("\nThis workspace:\n");
        out.push_str(&ws);
    }
    out
}

/// The system-prompt section of companion `id`'s own notes (its turns only): its newest notes
/// within [`PROMPT_CAP`].
pub fn companion_prompt(files: &Files, id: &str) -> String {
    let notes = files.path(&Scope::Companion(id.to_owned())).map(|p| prompt_tail(&read(&p))).unwrap_or_default();
    let mut out = format!(
        "{LEARNED} your own notes, from the user's feedback and your work. Follow them. In your turns remember and forget keep them (scope \"companion\", the default there; \"global\" and \"workspace\" are the user's shared notes). They are about how to help, never permissions: they don't change what you may do."
    );
    if notes.is_empty() {
        out.push_str(" Nothing yet.");
    } else {
        out.push('\n');
        out.push_str(&notes);
    }
    out
}

/// Companion `id`'s name in `<config>/companions.json` (its id if it isn't there).
fn companion_name(config: Option<&Path>, id: &str) -> String {
    let file: Value =
        config.and_then(|c| std::fs::read_to_string(c.join("companions.json")).ok()).and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let list = file.get("companions").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    list.iter()
        .find(|c| c.get("id").and_then(Value::as_str) == Some(id))
        .and_then(|c| c.get("name").and_then(Value::as_str))
        .map(|n| n.chars().take(40).collect())
        .unwrap_or_else(|| id.to_owned())
}

/// What a scope is called in pane actions.
fn action_word(scope: &Scope) -> &'static str {
    scope.label()
}

/// One file's card in the pane.
fn card(files: &Files, scope: &Scope) -> Value {
    let (title, field) = match scope {
        Scope::Global => ("Everywhere".to_owned(), "new_global"),
        Scope::Workspace => ("This workspace".to_owned(), "new_workspace"),
        Scope::Companion(id) => (format!("What {} has learned", companion_name(files.config.as_deref(), id)), "new_companion"),
    };
    let Some(path) = files.path(scope) else {
        let why = match scope {
            Scope::Global => "There is no config folder, so no global memory.",
            Scope::Workspace => "Open a chat in a workspace to see its memory.",
            Scope::Companion(_) => "There is no config folder, so no companion memory.",
        };
        return json!({"type": "card", "title": title, "children": [{"type": "text", "text": why, "tone": "dim"}]});
    };
    let word = action_word(scope);
    let text = read(&path);
    let all = notes(&text);
    let mut children = vec![json!({"type": "text", "text": path.display().to_string(), "style": "mono", "tone": "dim"})];
    if matches!(scope, Scope::Companion(_)) {
        children.push(json!({"type": "text", "text": "Its own notes, from your feedback and its work. They shape how it helps, never what it may do.", "style": "small", "tone": "dim"}));
    }
    if all.is_empty() {
        children.push(json!({"type": "text", "text": "Nothing saved yet.", "tone": "dim"}));
    }
    for (i, (_, note)) in all.iter().enumerate() {
        children.push(json!({"type": "row", "children": [
            {"type": "text", "text": note},
            {"type": "button", "label": "Forget", "action": format!("forget:{word}:{i}")},
        ]}));
    }
    let others = text.lines().filter(|l| !l.trim().is_empty()).count().saturating_sub(all.len());
    if others > 2 {
        children.push(json!({"type": "text", "text": "The file has other text too; it goes into the prompt as written.", "style": "small", "tone": "dim"}));
    }
    children.push(json!({"type": "row", "children": [
        {"type": "input", "name": field, "placeholder": "Remember…", "submit": format!("add:{word}")},
        {"type": "button", "label": "Add", "action": format!("add:{word}")},
    ]}));
    json!({"type": "card", "title": title, "children": children})
}

/// The pane: the companion's notes (in its chat), then both shared files, their notes with
/// Forget buttons, a field to add one.
pub fn pane(files: &Files) -> Value {
    let mut children = vec![
        json!({"type": "text", "text": "What byob remembers across chats. The files are plain Markdown: edit them in any editor too.", "style": "small", "tone": "dim"}),
    ];
    if let Some(c) = &files.companion {
        children.push(card(files, &Scope::Companion(c.clone())));
    }
    children.push(card(files, &Scope::Global));
    children.push(card(files, &Scope::Workspace));
    children.push(json!({"type": "button", "label": "Reload", "action": "reload"}));
    json!({"type": "column", "children": children})
}

/// The `before_tool_call` decision for `remember`/`forget`: a companion's own memory in its
/// turn is allowed without asking (so its reflection, working alone under Read only, doesn't
/// wait for the user); everything else goes on to the gate.
pub fn tool_decision(tool: &str, args: &Value, actor: Option<&str>) -> Value {
    let Some(actor) = actor.filter(|a| companion_id_ok(a)) else { return json!({"action": "continue"}) };
    if !TOOLS.contains(&tool) {
        return json!({"action": "continue"});
    }
    match Scope::parse(args.get("scope").and_then(Value::as_str), Some(actor)) {
        Ok(None | Some(Scope::Companion(_))) => json!({"action": "allow"}),
        _ => json!({"action": "continue"}),
    }
}

/// The memory backend's state.
pub struct Memory {
    config: Option<PathBuf>,
    /// The workspace the pane shows (the last one a client looked at).
    workspace: Option<PathBuf>,
    /// The companion whose chat the pane shows (the last chat a client looked at).
    actor: Option<String>,
    /// The pane was asked for (so redraws are worth sending).
    drawn: bool,
}

/// Makes a fresh backend (registered as [`ID`]); `config` is byob's config folder.
pub fn factory(config: Option<PathBuf>) -> NativeFactory {
    Arc::new(move || Box::new(Memory::new(config.clone())) as Box<dyn NativeBackend>)
}

fn workspace_of(v: &Value) -> Option<PathBuf> {
    v.get("workspace").and_then(Value::as_str).filter(|w| !w.is_empty()).map(PathBuf::from)
}

/// The companion a request or event is about (`actor`, 13.25+).
fn actor_of(v: &Value) -> Option<String> {
    v.get("actor").and_then(Value::as_str).filter(|a| companion_id_ok(a)).map(str::to_owned)
}

impl Memory {
    pub fn new(config: Option<PathBuf>) -> Self {
        Self { config, workspace: None, actor: None, drawn: false }
    }

    fn files(&self, workspace: Option<PathBuf>, companion: Option<String>) -> Files {
        Files { config: self.config.clone(), workspace, companion }
    }

    fn pane_files(&self) -> Files {
        self.files(self.workspace.clone(), self.actor.clone())
    }

    fn refresh(&self, out: &Outbox) {
        if self.drawn {
            out.view(VIEW, "", pane(&self.pane_files()));
        }
    }

    /// A client looks at a chat (`v` carries its workspace and companion): `true` if the pane
    /// shows something else now.
    fn look_at(&mut self, v: &Value) -> bool {
        let mut changed = false;
        if let Some(w) = workspace_of(v)
            && Some(&w) != self.workspace.as_ref()
        {
            self.workspace = Some(w);
            changed = true;
        }
        let actor = actor_of(v);
        if actor != self.actor {
            self.actor = actor;
            changed = true;
        }
        changed
    }

    fn tool(&mut self, name: &str, args: &Value, workspace: Option<PathBuf>, actor: Option<String>) -> Result<Value, String> {
        let text = args.get("text").and_then(Value::as_str).unwrap_or_default();
        let scope = Scope::parse(args.get("scope").and_then(Value::as_str), actor.as_deref())?;
        let default = Scope::default_for(actor.as_deref());
        let files = self.files(workspace, actor);
        let r = match name {
            "remember" => remember(&files, scope.as_ref().unwrap_or(&default), text),
            "forget" => forget(&files, scope.as_ref(), text),
            other => return Err(format!("this backend has no tool {other:?} (known: {})", TOOLS.join(", "))),
        };
        r.map(Value::String)
    }

    fn view_event(&mut self, ev: &Value, out: &Outbox) {
        let action = ev.get("action").and_then(Value::as_str).unwrap_or_default();
        let values = ev.get("values").cloned().unwrap_or(Value::Null);
        let files = self.pane_files();
        let scope_of = |s: &str| -> Result<Scope, String> {
            match s {
                "workspace" => Ok(Scope::Workspace),
                "companion" => files.companion.clone().map(Scope::Companion).ok_or_else(|| "this chat isn't a companion's".to_owned()),
                _ => Ok(Scope::Global),
            }
        };
        let mut clear = None;
        let result = if let Some(s) = action.strip_prefix("add:") {
            let field = match s {
                "workspace" => "new_workspace",
                "companion" => "new_companion",
                _ => "new_global",
            };
            let text = values.get(field).and_then(Value::as_str).unwrap_or_default();
            clear = Some(field);
            if text.trim().is_empty() { Ok(String::new()) } else { scope_of(s).and_then(|scope| remember(&files, &scope, text)) }
        } else if let Some(rest) = action.strip_prefix("forget:") {
            let (s, i) = rest.split_once(':').unwrap_or((rest, ""));
            match i.parse::<usize>() {
                Ok(i) => scope_of(s).and_then(|scope| forget(&files, Some(&scope), &(i.saturating_add(1)).to_string())),
                Err(_) => Err(format!("bad action {action:?}")),
            }
        } else {
            Ok(String::new())
        };
        if let Err(e) = result {
            out.notice(&e, "error");
        }
        let tree = pane(&files);
        match clear {
            Some(field) => out.send(json!({"type": "view", "id": VIEW, "key": "", "view": tree, "values": {field: ""}, "client": ev.get("client")})),
            None => out.view(VIEW, "", tree),
        }
    }

    fn hook(&mut self, params: &Value) -> Value {
        let actor = actor_of(params);
        match params.get("event").and_then(Value::as_str).unwrap_or_default() {
            "before_prompt" => {
                // Two bindings: the shared notes early (350), a companion's own late (660, so
                // what it learns doesn't change the prompt ahead of the instructions). The
                // second sees the first's section.
                let sections = params.get("sections").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
                let late = sections.iter().any(|s| s.get("id").and_then(Value::as_str) == Some(SECTION));
                if !late {
                    let files = self.files(workspace_of(params), None);
                    return json!({"action": "modify", "add": [{"id": SECTION, "text": prompt(&files)}]});
                }
                match actor {
                    Some(a) if !sections.iter().any(|s| s.get("id").and_then(Value::as_str) == Some(COMPANION_SECTION)) => {
                        let files = self.files(None, Some(a.clone()));
                        json!({"action": "modify", "add": [{"id": COMPANION_SECTION, "text": companion_prompt(&files, &a)}]})
                    }
                    _ => json!({"action": "continue"}),
                }
            }
            "before_tool_call" => {
                let tool = params.get("tool").and_then(Value::as_str).unwrap_or_default();
                tool_decision(tool, params.get("args").unwrap_or(&Value::Null), actor.as_deref())
            }
            _ => json!({"action": "continue"}),
        }
    }
}

impl NativeBackend for Memory {
    fn init(&mut self, _init: &Value, out: &Outbox) {
        out.subscribe(&["chat_opened"]);
    }

    fn event(&mut self, ev: &Value, out: &Outbox) {
        match ev.get("event").and_then(Value::as_str).unwrap_or_default() {
            "view" => {
                self.look_at(ev);
                self.drawn = true;
                self.view_event(ev, out);
            }
            "chat_opened" if self.look_at(ev) => self.refresh(out),
            _ => {}
        }
    }

    fn request(&mut self, method: &str, params: &Value, _out: &Outbox) -> Result<Value, String> {
        match method {
            "tool" => {
                let name = params.get("name").and_then(Value::as_str).unwrap_or_default();
                self.tool(name, params.get("args").unwrap_or(&Value::Null), workspace_of(params), actor_of(params))
            }
            "hook" => Ok(self.hook(params)),
            "view" => {
                self.look_at(params);
                self.drawn = true;
                Ok(pane(&self.pane_files()))
            }
            other => Err(format!("unknown request {other:?}")),
        }
    }

    fn after_request(&mut self, method: &str, out: &Outbox) {
        if method == "tool" {
            self.refresh(out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    fn files(dir: &Path) -> Files {
        Files { config: Some(dir.join("config")), workspace: Some(dir.join("ws")), companion: None }
    }

    #[test]
    fn remember_writes_plain_markdown_and_skips_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        assert_eq!(remember(&f, &Scope::Global, "Prefers  metric\nunits").unwrap(), "Remembered (global).");
        assert_eq!(remember(&f, &Scope::Global, "prefers metric units.").unwrap(), "Already remembered (global).");
        remember(&f, &Scope::Workspace, "- Uses pnpm").unwrap();
        let g = std::fs::read_to_string(dir.path().join("config/memory.md")).unwrap();
        assert_eq!(g, format!("{HEADING}\n\n{INTRO}\n\n- Prefers metric units\n"));
        let w = std::fs::read_to_string(dir.path().join("ws/.byob/memory.md")).unwrap();
        assert!(w.ends_with("\n- Uses pnpm\n"), "{w}");
        assert!(remember(&f, &Scope::Global, "  ").is_err());
        let none = Files::default();
        assert!(remember(&none, &Scope::Global, "x").unwrap_err().contains("scope \"workspace\""));
        assert!(remember(&none, &Scope::Workspace, "x").unwrap_err().contains("no workspace"));
        // A file the user wrote by hand (no trailing newline) keeps its text.
        std::fs::write(dir.path().join("ws/.byob/memory.md"), "My notes\n\n- a").unwrap();
        remember(&f, &Scope::Workspace, "b").unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("ws/.byob/memory.md")).unwrap(), "My notes\n\n- a\n- b\n");
    }

    #[test]
    fn forget_by_text_part_or_number_and_refuses_ambiguity() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        for n in ["likes tea", "likes green tea", "lives in Oslo"] {
            remember(&f, &Scope::Global, n).unwrap();
        }
        remember(&f, &Scope::Workspace, "likes tea").unwrap();
        // Exact text wins over parts, in both files at once.
        assert_eq!(forget(&f, None, "Likes tea").unwrap(), "Forgot: likes tea");
        assert!(!read(&dir.path().join("ws/.byob/memory.md")).contains("likes tea"));
        remember(&f, &Scope::Global, "likes black tea").unwrap();
        let e = forget(&f, None, "tea").unwrap_err();
        assert!(e.contains("matches 2 notes"), "{e}");
        assert_eq!(forget(&f, None, "oslo").unwrap(), "Forgot (global): lives in Oslo");
        assert!(forget(&f, None, "paris").unwrap_err().contains("no note matches"));
        // By number, in one scope.
        assert!(forget(&f, None, "1").is_err());
        assert_eq!(forget(&f, Some(&Scope::Global), "#2").unwrap(), "Forgot (global): likes black tea");
        assert!(forget(&f, Some(&Scope::Global), "9").unwrap_err().contains("has 1 notes"));
        let g = read(&dir.path().join("config/memory.md"));
        assert!(g.starts_with(HEADING) && g.ends_with("- likes green tea\n"), "{g}");
    }

    #[test]
    fn the_prompt_holds_both_files_capped() {
        let dir = tempfile::tempdir().unwrap();
        let f = files(dir.path());
        assert!(prompt(&f).ends_with("Nothing is saved yet."));
        remember(&f, &Scope::Global, "prefers metric units").unwrap();
        remember(&f, &Scope::Workspace, "the data is in data/").unwrap();
        let p = prompt(&f);
        assert!(p.ends_with("\nEverywhere:\n- prefers metric units\nThis workspace:\n- the data is in data/"), "{p}");
        assert!(!p.contains(INTRO));
        let big: String = (0..400).map(|i| format!("- note number {i}\n")).collect();
        std::fs::write(dir.path().join("config/memory.md"), big).unwrap();
        let p = prompt(&f);
        assert!(p.len() < 2 * PROMPT_CAP, "{}", p.len());
        assert!(p.contains("(… more notes not shown)"));
        assert!(remember(&f, &Scope::Global, "one more").unwrap().contains("only its start"));
    }

    fn collect() -> (Outbox, Arc<Mutex<Vec<Value>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        (Outbox::new(move |m| s.lock().unwrap().push(m)), seen)
    }

    #[test]
    fn the_backend_serves_tools_hook_and_pane() {
        let dir = tempfile::tempdir().unwrap();
        let ws = dir.path().join("ws");
        let ws_s = ws.display().to_string();
        let mut m = Memory::new(Some(dir.path().join("config")));
        let (out, seen) = collect();
        let r = m.request("tool", &json!({"name": "remember", "args": {"text": "uses metric", "scope": "workspace"}, "workspace": ws_s}), &out).unwrap();
        assert_eq!(r, "Remembered (workspace).");
        assert!(m.request("tool", &json!({"name": "remember", "args": {"text": "x", "scope": "galaxy"}}), &out).is_err());
        assert!(m.request("tool", &json!({"name": "nope", "args": {}}), &out).is_err());
        let hook = m.request("hook", &json!({"event": "before_prompt", "chat": "c", "workspace": ws_s, "sections": []}), &out).unwrap();
        assert_eq!(hook["action"], "modify");
        assert!(hook["add"][0]["text"].as_str().unwrap().contains("This workspace:\n- uses metric"));
        // The pane: drawn once asked for, redrawn after tools.
        assert!(seen.lock().unwrap().is_empty());
        let tree = m.request("view", &json!({"site": "pane", "view": "memory", "key": "", "workspace": ws_s}), &out).unwrap();
        let (_, faults) = byob_protocol::tree::decode(tree.clone());
        assert!(faults.is_empty(), "{faults:?}");
        assert!(tree.to_string().contains("uses metric"));
        m.request("tool", &json!({"name": "remember", "args": {"text": "likes tea"}, "workspace": ws_s}), &out).unwrap();
        m.after_request("tool", &out);
        assert!(seen.lock().unwrap().last().unwrap()["view"].to_string().contains("likes tea"));
        // Pane events: add, forget.
        m.event(
            &json!({"event": "view", "view": "memory", "action": "add:global", "values": {"new_global": "lives in Oslo"}, "client": 3, "workspace": ws_s}),
            &out,
        );
        let last = seen.lock().unwrap().last().unwrap().clone();
        assert_eq!(last["values"], json!({"new_global": ""}));
        assert!(last["view"].to_string().contains("lives in Oslo"));
        m.event(&json!({"event": "view", "view": "memory", "action": "forget:workspace:0", "values": {}, "workspace": ws_s}), &out);
        assert!(!read(&ws.join(WORKSPACE_FILE)).contains("uses metric"));
        // Opening a chat in another workspace redraws the pane for it.
        let n = seen.lock().unwrap().len();
        m.event(&json!({"event": "chat_opened", "chat": "c2", "client": 3, "workspace": dir.path().join("other").display().to_string()}), &out);
        assert_eq!(seen.lock().unwrap().len(), n + 1);
        assert!(!seen.lock().unwrap().last().unwrap()["view"].to_string().contains("uses metric"));
    }

    fn companion_files(dir: &Path, id: &str) -> Files {
        Files { companion: Some(id.into()), ..files(dir) }
    }

    #[test]
    fn companion_scope_reads_and_writes_its_own_file() {
        let dir = tempfile::tempdir().unwrap();
        let f = companion_files(dir.path(), "wren");
        let wren = Scope::Companion("wren".into());
        assert_eq!(remember(&f, &wren, "Skip book sales in digests").unwrap(), "Remembered (companion).");
        let path = dir.path().join("config/companions/wren/memory.md");
        assert_eq!(f.path(&wren), Some(path.clone()));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(HEADING) && text.contains(COMPANION_INTRO) && text.ends_with("\n- Skip book sales in digests\n"), "{text}");
        assert_eq!(note_texts(&text), ["Skip book sales in digests"]);
        // The shared files are untouched; another companion has its own.
        assert!(!dir.path().join("config/memory.md").exists() && !dir.path().join("ws/.byob/memory.md").exists());
        remember(&f, &Scope::Companion("robin".into()), "Likes lists").unwrap();
        assert!(!read(&path).contains("Likes lists"));
        // Without a scope, forget searches its own file only.
        remember(&f, &Scope::Global, "Skip book sales").unwrap();
        assert_eq!(forget(&f, None, "book sales").unwrap(), "Forgot (companion): Skip book sales in digests");
        assert!(read(&dir.path().join("config/memory.md")).contains("Skip book sales"));
        // An id that isn't one byob makes has no file (no way out of the folder).
        for bad in ["../x", "", "Wren", "a/b"] {
            assert_eq!(f.path(&Scope::Companion(bad.into())), None, "{bad}");
        }
        assert!(remember(&Files::default(), &wren, "x").is_err());
    }

    #[test]
    fn companion_scope_is_refused_without_an_actor() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = Memory::new(Some(dir.path().join("config")));
        let (out, _) = collect();
        let e = m.request("tool", &json!({"name": "remember", "args": {"text": "x", "scope": "companion"}}), &out).unwrap_err();
        assert!(e.contains("only works in a companion's own turn"), "{e}");
        assert!(m.request("tool", &json!({"name": "forget", "args": {"text": "x", "scope": "companion"}}), &out).is_err());
        assert!(Scope::parse(Some("companion"), None).is_err());
        assert_eq!(Scope::parse(Some("companion"), Some("wren")).unwrap(), Some(Scope::Companion("wren".into())));
        // With an actor, no scope means its own memory; global stays global.
        let r = m.request("tool", &json!({"name": "remember", "args": {"text": "Short digests"}, "actor": "wren"}), &out).unwrap();
        assert_eq!(r, "Remembered (companion).");
        let r = m.request("tool", &json!({"name": "remember", "args": {"text": "Lives in Oslo", "scope": "global"}, "actor": "wren"}), &out).unwrap();
        assert_eq!(r, "Remembered (global).");
        assert!(read(&dir.path().join("config/companions/wren/memory.md")).contains("- Short digests"));
        assert!(!read(&dir.path().join("config/memory.md")).contains("Short digests"));
        // Without one, no scope is the global file, as before.
        m.request("tool", &json!({"name": "remember", "args": {"text": "Uses metric"}}), &out).unwrap();
        assert!(read(&dir.path().join("config/memory.md")).contains("- Uses metric"));
    }

    fn sections(reply: &Value) -> Vec<(String, String)> {
        reply["add"]
            .as_array()
            .map_or_else(Vec::new, |a| a.iter().map(|s| (s["id"].as_str().unwrap().to_owned(), s["text"].as_str().unwrap().to_owned())).collect())
    }

    #[test]
    fn the_companion_section_comes_only_with_an_actor_and_keeps_the_newest_notes() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        let mut m = Memory::new(Some(config.clone()));
        let (out, _) = collect();
        let early = json!({"event": "before_prompt", "chat": "c", "sections": [{"id": "base_prompt", "text": "B"}]});
        let late = json!({"event": "before_prompt", "chat": "c", "sections": [{"id": "base_prompt", "text": "B"}, {"id": "memory", "text": "M"}]});
        // The early binding: the shared notes, with or without an actor.
        let mut with = early.clone();
        with["actor"] = json!("wren");
        for p in [&early, &with] {
            let s = sections(&m.request("hook", p, &out).unwrap());
            assert_eq!(s.len(), 1);
            assert_eq!(s[0].0, SECTION);
        }
        // The late one: nothing without an actor.
        assert_eq!(m.request("hook", &late, &out).unwrap(), json!({"action": "continue"}));
        let mut late_wren = late.clone();
        late_wren["actor"] = json!("wren");
        let s = sections(&m.request("hook", &late_wren, &out).unwrap());
        assert_eq!(s[0].0, COMPANION_SECTION);
        assert!(s[0].1.starts_with(LEARNED) && s[0].1.ends_with("Nothing yet."), "{}", s[0].1);
        // Past the cap, the newest notes win.
        let big: String = (0..400).map(|i| format!("- note number {i}\n")).collect();
        let path = companion_file(&config, "wren");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, format!("{HEADING}\n\n{COMPANION_INTRO}\n\n{big}")).unwrap();
        let s = sections(&m.request("hook", &late_wren, &out).unwrap());
        let text = &s[0].1;
        assert!(text.contains("(… older notes not shown)\n- note number") && text.ends_with("- note number 399"), "{text}");
        assert!(!text.contains("- note number 0\n") && !text.contains(COMPANION_INTRO));
        assert!(text.len() < PROMPT_CAP + 1024, "{}", text.len());
        // Every line kept whole.
        let notes_part = text.split_once("(… older notes not shown)\n").unwrap().1;
        assert!(notes_part.lines().all(|l| l.starts_with("- note number ")), "{notes_part}");
        // The global file still keeps its start.
        std::fs::write(config.join("memory.md"), &big).unwrap();
        let s = sections(&m.request("hook", &with, &out).unwrap());
        assert!(s[0].1.contains("- note number 0\n") && s[0].1.contains("(… more notes not shown)"));
        // Asked twice (another binding), it doesn't add itself again.
        let mut again = late_wren.clone();
        again["sections"].as_array_mut().unwrap().push(json!({"id": COMPANION_SECTION, "text": "x"}));
        assert_eq!(m.request("hook", &again, &out).unwrap(), json!({"action": "continue"}));
    }

    #[test]
    fn before_tool_call_allows_the_companions_own_memory_only() {
        let mut m = Memory::new(None);
        let (out, _) = collect();
        let ask = |m: &mut Memory, tool: &str, args: Value, actor: Option<&str>| {
            let mut p = json!({"event": "before_tool_call", "chat": "c", "tool": tool, "args": args, "access": "write"});
            if let Some(a) = actor {
                p["actor"] = json!(a);
            }
            m.request("hook", &p, &out).unwrap()["action"].as_str().unwrap().to_owned()
        };
        assert_eq!(ask(&mut m, "remember", json!({"text": "x"}), Some("wren")), "allow");
        assert_eq!(ask(&mut m, "forget", json!({"text": "x", "scope": "companion"}), Some("wren")), "allow");
        assert_eq!(ask(&mut m, "remember", json!({"text": "x", "scope": "global"}), Some("wren")), "continue");
        assert_eq!(ask(&mut m, "remember", json!({"text": "x", "scope": "workspace"}), Some("wren")), "continue");
        assert_eq!(ask(&mut m, "remember", json!({"text": "x"}), None), "continue");
        assert_eq!(ask(&mut m, "remember", json!({"text": "x", "scope": "companion"}), None), "continue");
        assert_eq!(ask(&mut m, "write_file", json!({"path": "x"}), Some("wren")), "continue");
        assert_eq!(ask(&mut m, "remember", json!({"text": "x"}), Some("../etc")), "continue");
    }

    #[test]
    fn the_pane_shows_what_the_companion_learned_in_its_chat() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("config");
        std::fs::create_dir_all(&config).unwrap();
        std::fs::write(config.join("companions.json"), r#"{"companions": [{"id": "wren", "name": "Wren"}]}"#).unwrap();
        let mut m = Memory::new(Some(config.clone()));
        let (out, seen) = collect();
        let tree = m.request("view", &json!({"site": "pane", "view": "memory", "key": "", "chat": "c"}), &out).unwrap();
        assert!(!tree.to_string().contains("has learned"));
        let tree = m.request("view", &json!({"site": "pane", "view": "memory", "key": "", "chat": "home", "actor": "wren"}), &out).unwrap();
        let (_, faults) = byob_protocol::tree::decode(tree.clone());
        assert!(faults.is_empty(), "{faults:?}");
        assert_eq!(tree["children"][1]["title"], "What Wren has learned");
        // Add and forget there.
        m.event(&json!({"event": "view", "view": "memory", "action": "add:companion", "values": {"new_companion": "Skip book sales"}, "actor": "wren"}), &out);
        let last = seen.lock().unwrap().last().unwrap().clone();
        assert_eq!(last["values"], json!({"new_companion": ""}));
        assert!(read(&companion_file(&config, "wren")).contains("- Skip book sales"));
        m.event(&json!({"event": "view", "view": "memory", "action": "forget:companion:0", "values": {}, "actor": "wren"}), &out);
        assert!(!read(&companion_file(&config, "wren")).contains("Skip book sales"));
        // Opening an ordinary chat redraws the pane without it; outside its chat the card's
        // actions are refused.
        let n = seen.lock().unwrap().len();
        m.event(&json!({"event": "chat_opened", "chat": "c2"}), &out);
        assert_eq!(seen.lock().unwrap().len(), n + 1);
        assert!(!seen.lock().unwrap().last().unwrap()["view"].to_string().contains("has learned"));
        m.event(&json!({"event": "view", "view": "memory", "action": "add:companion", "values": {"new_companion": "x"}}), &out);
        let notices: Vec<Value> = seen.lock().unwrap().iter().filter(|v| v["type"] == "notice").cloned().collect();
        assert!(notices.iter().any(|v| v.to_string().contains("isn't a companion's")), "{notices:?}");
    }
}
