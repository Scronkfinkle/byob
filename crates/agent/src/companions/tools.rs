//! The companion tools (named by the bundled `companions` plugin): `create_companion`,
//! `update_companion` and `delete_companion` (must confirm: a companion works later without
//! you, so the card says in plain words who it is, what it's for, what it may do alone and
//! how it reaches you), `list_companions` (read), and `update_goal` (read; only in a
//! companion's own turns, only its own goals). They ask the engine over its inbox
//! ([`crate::Input::Companion`]).
//!
//! Arguments are model output: every field is checked here or by
//! [`byob_types::companion::Companion::validated`].

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use byob_tools::{Access, Preview, Tool, ToolContext, ToolOutput, ToolSpec};
use byob_types::companion::{CHANNEL_DESKTOP, CHANNEL_PHONE, Companion, Goal, GoalStatus, Shape, words};
use byob_types::config::Approvals;
use serde_json::{Value, json};

use super::Op;
use super::schedule::{CHECK_IN_AT, CHECK_IN_FIELD};
use crate::Input;

/// How long a tool waits for the engine.
const TIMEOUT: Duration = Duration::from_secs(10);

pub const CREATE: &str = "create_companion";
pub const UPDATE: &str = "update_companion";
pub const DELETE: &str = "delete_companion";
pub const LIST: &str = "list_companions";
pub const UPDATE_GOAL: &str = "update_goal";

pub(crate) fn request(inbox: &Sender<Input>, chat: Option<&str>, op: Op, cancel: &AtomicBool) -> Result<String, String> {
    let (reply, answer) = channel();
    inbox.send(Input::Companion { chat: chat.map(str::to_owned), op, reply }).map_err(|_| "byob is shutting down".to_owned())?;
    let started = Instant::now();
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("stopped".into());
        }
        match answer.recv_timeout(Duration::from_millis(50)) {
            Ok(r) => return r,
            Err(RecvTimeoutError::Timeout) if started.elapsed() < TIMEOUT => {}
            Err(_) => return Err("byob didn't answer in time".into()),
        }
    }
}

fn output(r: Result<String, String>) -> ToolOutput {
    match r {
        Ok(t) => ToolOutput::ok(t),
        Err(e) => ToolOutput::err(e),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn approvals(v: &str) -> Result<Approvals, String> {
    Ok(match v.trim().to_ascii_lowercase().replace([' ', '-'], "_").as_str() {
        "read_only" | "readonly" | "read" => Approvals::ReadOnly,
        "ask" | "ask_before_changes" => Approvals::Ask,
        "allow_edits" | "edit_freely" | "edits" => Approvals::AllowEdits,
        "allow_all" | "work_freely" | "all" => Approvals::AllowAll,
        other => return Err(format!("may_do_alone {other:?} isn't one of read_only, ask, allow_edits, allow_all")),
    })
}

fn shape(v: &str) -> Result<Shape, String> {
    Ok(match v.trim().to_ascii_lowercase().as_str() {
        "circle" => Shape::Circle,
        "squircle" => Shape::Squircle,
        "hexagon" => Shape::Hexagon,
        "blob" => Shape::Blob,
        other => return Err(format!("shape {other:?} isn't one of circle, squircle, hexagon, blob")),
    })
}

/// Apply the companion fields in `args` to `c` (create: a blank one; update: the current one).
pub(crate) fn apply(mut c: Companion, args: &Value) -> Result<Companion, String> {
    if !args.is_object() {
        return Err("the arguments are an object".into());
    }
    if let Some(n) = args.get("name").and_then(Value::as_str) {
        n.clone_into(&mut c.name);
    }
    if let Some(a) = args.get("about").and_then(Value::as_str) {
        a.clone_into(&mut c.about);
    }
    if let Some(a) = args.get("tagline").and_then(Value::as_str) {
        a.clone_into(&mut c.tagline);
    }
    if let Some(goals) = args.get("goals") {
        let Some(list) = goals.as_array() else { return Err("goals is a list of short sentences".into()) };
        let mut out = Vec::new();
        for g in list {
            let Some(t) = g.as_str().map(str::trim).filter(|t| !t.is_empty()) else { return Err("each goal is a short sentence".into()) };
            // A goal kept by its text keeps its id and progress.
            match c.goals.iter().find(|old| old.text.eq_ignore_ascii_case(t)) {
                Some(old) => out.push(old.clone()),
                None => out.push(Goal { text: t.to_owned(), ..Goal::default() }),
            }
        }
        c.goals = out;
    }
    if let Some(v) = text(args, "icon") {
        v.clone_into(&mut c.look.icon);
    }
    if let Some(v) = args.get("color").and_then(Value::as_str) {
        v.trim().clone_into(&mut c.look.color);
    }
    if let Some(v) = text(args, "shape") {
        c.look.shape = shape(v)?;
    }
    if let Some(v) = args.get("glyph").and_then(Value::as_str) {
        v.trim().clone_into(&mut c.look.glyph);
    }
    if let Some(v) = text(args, "may_do_alone") {
        c.unattended = approvals(v)?;
    }
    if let Some(on) = args.get("text_me").and_then(Value::as_bool) {
        c.channels.retain(|ch| ch != CHANNEL_PHONE);
        if on {
            c.channels.push(CHANNEL_PHONE.to_owned());
        }
    }
    if let Some(v) = args.get("check_in") {
        match v {
            Value::Null => {
                c.extra.insert(CHECK_IN_FIELD.into(), Value::Null);
            }
            Value::String(s) if byob_types::companion::hh_mm(s).is_some() => {
                c.extra.insert(CHECK_IN_FIELD.into(), Value::String(s.trim().to_owned()));
            }
            _ => return Err("check_in is a 24-hour time like 08:00, or null for none".into()),
        }
    }
    if let Some(v) = args.get("model") {
        c.model = v.as_str().map(str::to_owned).filter(|s| !s.trim().is_empty());
    }
    Ok(c)
}

/// What it may do on its own, and what waits for you, in words.
fn alone(a: Approvals) -> (&'static str, &'static str) {
    match a {
        Approvals::ReadOnly | Approvals::Ask => {
            ("Read files, your mail and calendar, and the web", "Change files, run commands, send anything or spend money. It asks you first.")
        }
        Approvals::AllowEdits => ("Read, and change files on its own computer", "Run commands, send anything or spend money. It asks you first."),
        Approvals::AllowAll | Approvals::Yolo => ("Anything it needs without asking", "Send email and the like: those always ask you first."),
    }
}

fn reaches(c: &Companion) -> String {
    match (c.reaches(CHANNEL_DESKTOP), c.reaches(CHANNEL_PHONE)) {
        (true, true) => "Desktop notifications and texts to your phone".into(),
        (true, false) => "Desktop notifications".into(),
        (false, true) => "Texts to your phone".into(),
        (false, false) => "Only in its chat".into(),
    }
}

/// The companion's card, in plain words.
fn card(c: &Companion) -> Vec<(String, String)> {
    let (can, cant) = alone(c.unattended);
    let mut look = format!("{} {}", c.look.icon, format!("{:?}", c.look.shape).to_lowercase());
    if !c.look.color.is_empty() {
        look.push_str(&format!(", {}", c.look.color));
    }
    if !c.look.glyph.is_empty() {
        look.push_str(&format!(", \u{201c}{}\u{201d}", c.look.glyph));
    }
    let mut fields = vec![(words::TITLE_ONE.to_owned(), c.name.trim().to_owned()), ("Looks".to_owned(), look)];
    let line = c.line();
    if !line.is_empty() {
        fields.push(("In a line".to_owned(), line));
    }
    if !c.about.trim().is_empty() {
        fields.push(("What it's for".to_owned(), c.about.trim().to_owned()));
    }
    if !c.goals.is_empty() {
        fields.push(("Goals".to_owned(), c.goals.iter().map(|g| format!("• {}", g.text.trim())).collect::<Vec<_>>().join("\n")));
    }
    fields.push(("On its own it can".to_owned(), can.to_owned()));
    fields.push(("It can't".to_owned(), cant.to_owned()));
    fields.push(("Reaches you".to_owned(), reaches(c)));
    match c.extra.get(CHECK_IN_FIELD) {
        Some(Value::String(t)) => fields.push(("Checks in".to_owned(), format!("Every day at {t}"))),
        Some(Value::Null) => fields.push(("Checks in".to_owned(), "Only when you ask".to_owned())),
        _ => {}
    }
    if let Some(m) = &c.model {
        fields.push(("Model".to_owned(), m.clone()));
    }
    fields
}

const WARNING: &str =
    "A companion works by itself while byob runs: it checks in, keeps an eye on what you asked, and tells you what it finds. Check what it may do on its own.";

fn params(create: bool) -> Value {
    let mut props = json!({
        "name": {"type": "string", "description": "Its name, short and friendly (\"Wren\"); at most 40 characters, not one another companion has."},
        "about": {"type": "string", "description": "Who it is and what it's for, in a few sentences: what to keep an eye on, how to talk. Written as a description of it (\"You keep an eye on…\")."},
        "tagline": {"type": "string", "description": "What it's for in one plain line, said of it (\"Watches the club mail\"); no ids."},
        "goals": {"type": "array", "items": {"type": "string"}, "description": "Its goals, each a short sentence (at most 12): what it keeps working toward."},
        "icon": {"type": "string", "description": "A Phosphor icon name for its avatar (bird, leaf, books, flower, coffee, robot, sparkle, …)."},
        "color": {"type": "string", "description": "Its color, #rrggbb; omit for one made from its name."},
        "shape": {"type": "string", "enum": ["circle", "squircle", "hexagon", "blob"], "description": "Its avatar's outline."},
        "glyph": {"type": "string", "description": "Initials or one emoji shown on its avatar instead of the icon (optional)."},
        "may_do_alone": {"type": "string", "enum": ["read_only", "ask", "allow_edits", "allow_all"], "description": "What it may do without asking when it works on its own. Default read_only: anything else (changing files, sending, spending) waits for the user. Only widen it when the user asked for that."},
        "text_me": {"type": "boolean", "description": "Also text the user's phone (My phone), not just desktop notifications."},
        "check_in": {"type": ["string", "null"], "description": "Its daily check-in, a 24-hour HH:MM (\"every morning\" is 08:00); null for none."},
        "model": {"type": "string", "description": "A saved model's id; omit for the default model."},
    });
    if create {
        json!({"type": "object", "properties": props, "required": ["name", "tagline", "about"]})
    } else {
        props["id"] = json!({"type": "string", "description": "The companion's id (list_companions shows them)."});
        json!({"type": "object", "properties": props, "required": ["id"]})
    }
}

fn id_arg(args: &Value) -> Result<String, String> {
    let id = text(args, "id").ok_or("give the companion's id (list_companions shows them)")?;
    if byob_types::companion::id_ok(id) { Ok(id.to_owned()) } else { Err(format!("{id:?} isn't a companion id")) }
}

/// `create_companion`.
pub struct CreateCompanion {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for CreateCompanion {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: CREATE.into(),
            description: "Make a companion: a named helper with goals that keeps working on them by itself while byob runs (a check-in every morning, watches), in a home chat of its own, and tells the user what it finds. The user confirms it on a card first.".into(),
            parameters: params(true),
        }
    }

    fn title(&self, args: &Value) -> String {
        format!("Made the companion {}", text(args, "name").unwrap_or("(unnamed)"))
    }

    fn pending_title(&self, args: &Value) -> String {
        format!("Make the companion {}", text(args, "name").unwrap_or("(unnamed)"))
    }

    fn preview(&self, args: &Value, _workspace: &Path) -> Option<Preview> {
        let c = apply(Companion::default(), args).ok()?;
        Some(Preview::Args { code: None, fields: card(&c), more: 0 })
    }

    fn card(&self, args: &Value) -> Option<byob_tools::Card> {
        let c = apply(Companion::default(), args).ok()?;
        let words = byob_protocol::CardWords { access: "Makes a companion".into(), allow: Some("Create".into()), deny: Some("Not now".into()) };
        Some(byob_tools::Card { fields: card(&c), words })
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Write
    }

    fn always_ask(&self, _args: &Value) -> Option<String> {
        Some(WARNING.into())
    }

    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        let mut c = match apply(Companion::default(), args) {
            Ok(c) => c,
            Err(e) => return ToolOutput::err(e),
        };
        // A check-in every morning unless it said otherwise.
        c.extra.entry(CHECK_IN_FIELD.to_owned()).or_insert_with(|| Value::String(CHECK_IN_AT.into()));
        output(request(&self.inbox, ctx.chat(), Op::Create { companion: Box::new(c) }, ctx.cancel_flag()))
    }
}

/// `update_companion`.
pub struct UpdateCompanion {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for UpdateCompanion {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: UPDATE.into(),
            description: "Change a companion: only the fields you give change (goals replaces its goal list). The user confirms it on a card.".into(),
            parameters: params(false),
        }
    }

    fn title(&self, args: &Value) -> String {
        format!("Updated the companion {}", text(args, "id").unwrap_or("?"))
    }

    fn pending_title(&self, args: &Value) -> String {
        format!("Change the companion {}", text(args, "id").unwrap_or("?"))
    }

    fn preview(&self, args: &Value, _workspace: &Path) -> Option<Preview> {
        let base = Companion { name: text(args, "id").unwrap_or("?").to_owned(), ..Companion::default() };
        let after = apply(base, args).ok()?;
        let has = |k: &str| args.get(k).is_some();
        let fields = card(&after)
            .into_iter()
            .filter(|(k, _)| match k.as_str() {
                k if k == words::TITLE_ONE => true,
                "Looks" => has("icon") || has("color") || has("shape") || has("glyph"),
                "In a line" => has("tagline"),
                "What it's for" => has("about"),
                "Goals" => has("goals"),
                "On its own it can" | "It can't" => has("may_do_alone"),
                "Reaches you" => has("text_me"),
                "Checks in" => has("check_in"),
                "Model" => has("model"),
                _ => false,
            })
            .collect();
        Some(Preview::Args { code: None, fields, more: 0 })
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Write
    }

    fn always_ask(&self, _args: &Value) -> Option<String> {
        Some(WARNING.into())
    }

    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        let id = match id_arg(args) {
            Ok(id) => id,
            Err(e) => return ToolOutput::err(e),
        };
        let args = args.clone();
        let op = Op::Update { id, apply: Box::new(move |c| apply(c, &args)) };
        output(request(&self.inbox, ctx.chat(), op, ctx.cancel_flag()))
    }
}

/// `delete_companion`.
pub struct DeleteCompanion {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for DeleteCompanion {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: DELETE.into(),
            description: "Delete a companion (its chats and files stay). The user confirms it.".into(),
            parameters: json!({"type": "object", "properties": {"id": {"type": "string", "description": "The companion's id."}}, "required": ["id"]}),
        }
    }

    fn title(&self, args: &Value) -> String {
        format!("Deleted the companion {}", text(args, "id").unwrap_or("?"))
    }

    fn pending_title(&self, args: &Value) -> String {
        format!("Delete the companion {}", text(args, "id").unwrap_or("?"))
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Write
    }

    fn always_ask(&self, _args: &Value) -> Option<String> {
        Some("It stops working for you for good; its chats and files stay.".into())
    }

    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        match id_arg(args) {
            Ok(id) => output(request(&self.inbox, ctx.chat(), Op::Delete { id }, ctx.cancel_flag())),
            Err(e) => ToolOutput::err(e),
        }
    }
}

/// `list_companions`.
pub struct ListCompanions {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for ListCompanions {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: LIST.into(),
            description: "List the companions: id, name, awake or paused, what each is for, its goals and what it may do on its own.".into(),
            parameters: json!({"type": "object", "properties": {}}),
        }
    }

    fn title(&self, _args: &Value) -> String {
        "Listed the companions".into()
    }

    fn pending_title(&self, _args: &Value) -> String {
        "List the companions".into()
    }

    fn access(&self, _args: &Value) -> Access {
        Access::Read
    }

    fn repeatable(&self, _args: &Value) -> bool {
        true
    }

    fn run(&self, _args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        output(request(&self.inbox, ctx.chat(), Op::List, ctx.cancel_flag()))
    }
}

/// `update_goal`: only in a companion's own turns, only its own goals.
pub struct UpdateGoal {
    pub(crate) inbox: Sender<Input>,
}

impl Tool for UpdateGoal {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: UPDATE_GOAL.into(),
            description: "Record where one of your goals stands: its progress in a sentence or two, and its status (done when it's reached, paused when the user put it aside).".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "goal": {"type": "string", "description": "The goal's id (like g1, from your instructions)."},
                    "progress": {"type": "string", "description": "Where it stands now, briefly (replaces the last note; at most 1000 characters)."},
                    "status": {"type": "string", "enum": ["active", "done", "paused"]}
                },
                "required": ["goal"]
            }),
        }
    }

    fn title(&self, args: &Value) -> String {
        format!("Updated goal {}", text(args, "goal").unwrap_or("?"))
    }

    fn pending_title(&self, args: &Value) -> String {
        format!("Update goal {}", text(args, "goal").unwrap_or("?"))
    }

    /// Its own notes: a read-only companion keeps them too.
    fn access(&self, _args: &Value) -> Access {
        Access::Read
    }

    fn repeatable(&self, _args: &Value) -> bool {
        true
    }

    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        let Some(goal) = text(args, "goal") else { return ToolOutput::err("say which goal (its id)") };
        let status = match text(args, "status").map(str::to_ascii_lowercase).as_deref() {
            None => None,
            Some("active") => Some(GoalStatus::Active),
            Some("done") => Some(GoalStatus::Done),
            Some("paused") => Some(GoalStatus::Paused),
            Some(other) => return ToolOutput::err(format!("status {other:?} isn't one of active, done, paused")),
        };
        let progress = args.get("progress").and_then(Value::as_str).map(str::to_owned);
        let op = Op::UpdateGoal { goal: goal.to_owned(), status, progress };
        output(request(&self.inbox, ctx.chat(), op, ctx.cancel_flag()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_make_a_companion_and_its_card_says_it_plainly() {
        let args = json!({"name": "Wren", "about": "Keeps an eye on the garden club mail.", "goals": ["Watch the club mail", "Track my reading list"], "icon": "bird", "shape": "blob", "text_me": true});
        let c = apply(Companion::default(), &args).unwrap().validated().unwrap();
        assert_eq!((c.name.as_str(), c.goals.len(), c.look.shape, c.unattended), ("Wren", 2, Shape::Blob, Approvals::ReadOnly));
        assert!(c.reaches(CHANNEL_PHONE) && c.reaches(CHANNEL_DESKTOP));
        let fields = card(&c);
        let keys: Vec<&str> = fields.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["Companion", "Looks", "In a line", "What it's for", "Goals", "On its own it can", "It can't", "Reaches you"]);
        assert!(fields[6].1.contains("asks you first"), "{:?}", fields[6]);
        assert!(apply(Companion::default(), &json!({"may_do_alone": "yolo"})).is_err());
        assert!(apply(Companion::default(), &json!({"check_in": "25:00"})).is_err());
        assert!(apply(Companion::default(), &json!({"goals": "one"})).is_err());
        // updating goals by text keeps their ids and progress
        let mut c = c;
        c.goals[0].progress = "read 3 mails".into();
        let after = apply(c, &json!({"goals": ["watch the club mail", "Find a shed"]})).unwrap().validated().unwrap();
        assert_eq!((after.goals[0].id.as_str(), after.goals[0].progress.as_str()), ("g1", "read 3 mails"));
        assert_eq!(after.goals[1].text, "Find a shed");
    }

    /// A companion made in a chat takes a short plain line for under its name; the persona
    /// the model writes ("You help with…") stays its `about`.
    #[test]
    fn create_takes_a_tagline() {
        let params = params(true);
        assert!(params["properties"]["tagline"].is_object());
        assert!(params["required"].as_array().is_some_and(|r| r.iter().any(|v| v == "tagline")));
        let args = json!({"name": "Juniper", "tagline": "Shed kits and my knee plan", "about": "You help with the user's home projects and fitness."});
        let c = apply(Companion::default(), &args).unwrap().validated().unwrap();
        assert_eq!((c.tagline.as_str(), c.line().as_str()), ("Shed kits and my knee plan", "Shed kits and my knee plan"));
        assert!(card(&c).iter().any(|(k, v)| k == "In a line" && v == "Shed kits and my knee plan"));
        // Without one, a line said of it, not to it.
        let c = apply(Companion::default(), &json!({"name": "Juniper", "about": "You help with the user's home projects."})).unwrap().validated().unwrap();
        assert_eq!(c.line(), "Helps with your home projects.");
    }
}
