//! Engine-level tests of the tool loop and approvals against a scripted fake server.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use byob_protocol::{ApprovalAnswer, ClientMsg, Connection, Entry, FileChange, ServerMsg, Step, StepStatus, ToolAccess};
use byob_tools::{Access, Registry, Tool, ToolContext, ToolOutput, ToolSpec};
use byob_types::InferenceConfig;
use serde_json::{Value, json};

use crate::{EngineConfig, EngineHandle, LocalConnection, Policy, Rule};

#[derive(Clone)]
pub(crate) enum Reply {
    Text(&'static str),
    /// (name, raw arguments)
    Calls(Vec<(String, String)>),
    /// Text, then one call.
    Mixed(&'static str, &'static str, &'static str),
    /// An HTTP error with this status and message (from [`fake_llm`]; elsewhere, an error in
    /// the stream).
    Http(u16, &'static str),
    /// An error frame in the stream.
    StreamError(&'static str),
    /// Reasoning, then the reply.
    Reasoned(&'static str, Box<Reply>),
    /// Text cut off at the output limit (`finish_reason: length`).
    Cut(&'static str),
}

pub(crate) fn call(name: &str, args: &str) -> Reply {
    Reply::Calls(vec![(name.into(), args.into())])
}

pub(crate) fn sse(reply: &Reply) -> String {
    let frame = |v: Value| format!("data: {v}\n\n");
    let mut out = String::new();
    match reply {
        Reply::Text(t) => {
            for w in t.split_inclusive(' ') {
                out += &frame(json!({"choices":[{"delta":{"content": w}}]}));
            }
            out += &frame(json!({"choices":[{"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":5}}));
        }
        Reply::Calls(calls) => {
            for (i, (name, args)) in calls.iter().enumerate() {
                // Split the arguments over two chunks like real servers do.
                let mid = args.char_indices().nth(args.chars().count() / 2).map_or(0, |(i, _)| i);
                let (a, b) = args.split_at(mid);
                out += &frame(
                    json!({"choices":[{"delta":{"tool_calls":[{"index":i,"id":format!("c{i}"),"type":"function","function":{"name":name,"arguments":a}}]}}]}),
                );
                out += &frame(json!({"choices":[{"delta":{"tool_calls":[{"index":i,"function":{"arguments":b}}]}}]}));
            }
            out += &frame(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}));
        }
        Reply::Cut(t) => {
            out += &frame(json!({"choices":[{"delta":{"content": t}}]}));
            out += &frame(json!({"choices":[{"delta":{},"finish_reason":"length"}],"usage":{"prompt_tokens":10,"completion_tokens":8192}}));
        }
        Reply::Mixed(text, name, args) => {
            out += &frame(json!({"choices":[{"delta":{"content": text}}]}));
            out += &frame(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"m0","type":"function","function":{"name":name,"arguments":args}}]}}]}));
        }
        Reply::Http(_, m) | Reply::StreamError(m) => out += &frame(json!({"error":{"message": m}})),
        Reply::Reasoned(thought, then) => return frame(json!({"choices":[{"delta":{"reasoning_content": thought}}]})) + &sse(then),
    }
    out + "data: [DONE]\n\n"
}

/// Requests the fake server received, as JSON.
pub(crate) type Requests = Arc<Mutex<Vec<Value>>>;

/// Replies with `script` in order (repeating the last one); requests without `tools`
/// always get `no_tools`.
pub(crate) fn fake_llm(script: Vec<Reply>, no_tools: &'static str) -> (String, Requests) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let requests: Requests = Arc::default();
    let seen = Arc::clone(&requests);
    std::thread::spawn(move || {
        let mut n = 0usize;
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let body = read_request(&mut s);
            let has_tools = body.get("tools").is_some();
            seen.lock().unwrap().push(body);
            let reply = if has_tools { script.get(n).or(script.last()).cloned().unwrap_or(Reply::Text("ok")) } else { Reply::Text(no_tools) };
            n += 1;
            if let Reply::Http(status, m) = reply {
                let body = json!({"error":{"code":status,"message":m}}).to_string();
                let _ = write!(s, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                continue;
            }
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n{}", sse(&reply));
        }
    });
    (format!("http://{addr}/v1"), requests)
}

pub(crate) fn read_request(s: &mut std::net::TcpStream) -> Value {
    let mut r = BufReader::new(s);
    let mut len = 0usize;
    loop {
        let mut line = String::new();
        if r.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
        {
            len = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; len];
    let _ = r.read_exact(&mut body);
    serde_json::from_slice(&body).unwrap_or(Value::Null)
}

/// A test tool: returns `text` (or `reply`), counts runs.
pub(crate) struct Fake {
    pub(crate) name: &'static str,
    pub(crate) access: Access,
    pub(crate) runs: Arc<AtomicUsize>,
    pub(crate) reply: Option<String>,
    pub(crate) change: bool,
}

impl Tool for Fake {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: self.name.into(), description: "test".into(), parameters: json!({"type":"object"}) }
    }
    fn title(&self, args: &Value) -> String {
        format!("{} {}", self.name, args.get("text").and_then(Value::as_str).unwrap_or(""))
    }
    fn access(&self, _args: &Value) -> Access {
        self.access
    }
    fn run(&self, args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        self.runs.fetch_add(1, Ordering::SeqCst);
        if self.name == "boom" {
            panic!("tool bug");
        }
        let mut out = ToolOutput::ok(self.reply.clone().unwrap_or_else(|| args.get("text").and_then(Value::as_str).unwrap_or("").to_owned()));
        if self.change {
            out.changes.push(byob_tools::FileChange::Created(ctx.workspace.join("a.txt")));
        }
        if self.name == "look" {
            out.images.push(format!("data:image/png;base64,{}", out.text));
        }
        out
    }
}

struct Harness {
    engine: EngineHandle,
    requests: Requests,
    pub(crate) runs: Arc<AtomicUsize>,
}

fn harness(script: Vec<Reply>, tool: &'static str, access: Access) -> Harness {
    harness_with(script, tool, access, None)
}

fn harness_with(script: Vec<Reply>, tool: &'static str, access: Access, reply: Option<String>) -> Harness {
    harness_at(script, tool, access, reply, None)
}

fn harness_at(script: Vec<Reply>, tool: &'static str, access: Access, reply: Option<String>, paths: Option<byob_store::Paths>) -> Harness {
    harness_defaults(script, tool, access, reply, paths, crate::Layer::default())
}

fn harness_defaults(
    script: Vec<Reply>,
    tool: &'static str,
    access: Access,
    reply: Option<String>,
    paths: Option<byob_store::Paths>,
    defaults: crate::Layer,
) -> Harness {
    let (url, requests) = fake_llm(script, "final answer");
    let runs = Arc::new(AtomicUsize::new(0));
    let mut tools = Registry::default();
    tools.register(Arc::new(Fake { name: tool, access, runs: Arc::clone(&runs), reply, change: access == Access::Write }));
    let config = EngineConfig {
        inference: InferenceConfig { base_url: url, ..Default::default() },
        workspace: PathBuf::from("/ws"),
        tools,
        policy: None,
        defaults,
        scoped_keys: Default::default(),
        workspaces_root: None,
        register_workspace: false,
        system_prompt: crate::turn::DEFAULT_SYSTEM_PROMPT.into(),
        paths,
        auto_title: false,
        storage: byob_store::StorageKind::default(),
        chats_folder: None,
        adapt: crate::AdaptOptions::default(),
        compaction: crate::CompactOptions::default(),
        agents: Vec::new(),
        models: Default::default(),
        profiles: Default::default(),
        profile_keys: Default::default(),
        roles: Default::default(),
        subagents: Default::default(),
        onboarded: false,
        detect_local: false,
        envs: None,
        plugins: None,
        channels: Default::default(),
        artifact_types: Default::default(),
        clock: crate::system_clock(),
        review_timeout: crate::review::DEFAULT_TIMEOUT,
        seitan_relay: None,
    };
    Harness { engine: EngineHandle::spawn_with(config).unwrap(), requests, runs }
}

pub(crate) fn recv(conn: &mut LocalConnection) -> ServerMsg {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(m) = conn.try_recv() {
            return m;
        }
        assert!(Instant::now() < deadline, "timed out waiting for engine");
        std::thread::sleep(Duration::from_millis(2));
    }
}

fn client(h: &Harness) -> (LocalConnection, Vec<Entry>) {
    let mut c = h.engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    // Hello is answered with the chat list, State, ChatOpened and the Transcript.
    loop {
        if let ServerMsg::Transcript { entries } = recv(&mut c) {
            return (c, entries);
        }
    }
}

/// Mirror of what a UI keeps.
#[derive(Default)]
struct View {
    entries: Vec<Entry>,
    error: Option<Option<String>>,
}

impl View {
    fn apply(&mut self, msg: ServerMsg) {
        match msg {
            ServerMsg::Transcript { entries } => self.entries = entries,
            ServerMsg::EntryAdded(e) => self.entries.push(e),
            ServerMsg::EntryDelta { id, content, reasoning } => {
                if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                    e.append(&content, &reasoning);
                }
            }
            ServerMsg::StepUpdated { entry, step } => {
                if let Some(e) = self.entries.iter_mut().find(|e| e.id == entry) {
                    e.upsert_step(step);
                }
            }
            ServerMsg::EntryFinished { id, error, .. } => {
                if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
                    e.done = true;
                }
                self.error = Some(error);
            }
            _ => {}
        }
    }

    fn reply(&self) -> &Entry {
        self.entries.last().unwrap()
    }
}

/// Run a turn to the end; `on_wait` answers each approval card as it appears.
fn run_turn(c: &mut LocalConnection, text: &str, mut on_wait: impl FnMut(&Step, &mut LocalConnection)) -> View {
    let mut view = View::default();
    c.send(ClientMsg::SendMessage { text: text.into(), attachments: vec![] });
    while view.error.is_none() {
        let msg = recv(c);
        if let ServerMsg::StepUpdated { step, .. } = &msg
            && step.status == StepStatus::Waiting
        {
            let step = step.clone();
            view.apply(msg);
            on_wait(&step, c);
            continue;
        }
        view.apply(msg);
    }
    view
}

fn messages(req: &Value) -> Vec<Value> {
    req["messages"].as_array().cloned().unwrap_or_default()
}

fn tool_results(req: &Value) -> Vec<String> {
    messages(req).iter().filter(|m| m["role"] == "tool").map(|m| m["content"].as_str().unwrap_or("").to_owned()).collect()
}

#[test]
fn tool_call_then_answer() {
    let h = harness(vec![call("echo", r#"{"text":"pong"}"#), Reply::Text("The answer is pong")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "ping?", |_, _| panic!("reads must not ask"));
    assert_eq!(view.error, Some(None));
    let reply = view.reply();
    assert_eq!(reply.content, "The answer is pong");
    assert_eq!(reply.steps.len(), 1);
    let step = &reply.steps[0];
    assert_eq!((step.status, step.access, step.title.as_str(), step.detail.as_str()), (StepStatus::Done, ToolAccess::Read, "echo pong", "pong"));
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);

    let reqs = h.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["tools"][0]["function"]["name"], "echo");
    let second = messages(&reqs[1]);
    let assistant = &second[second.len() - 2];
    assert_eq!(assistant["tool_calls"][0]["function"]["arguments"], r#"{"text":"pong"}"#);
    assert_eq!(assistant["tool_calls"][0]["id"], "c0");
    let tool = &second[second.len() - 1];
    assert_eq!((tool["role"].as_str(), tool["tool_call_id"].as_str(), tool["content"].as_str()), (Some("tool"), Some("c0"), Some("pong")));
}

/// The `image_url`s of a request, in order, and the notes for images no longer kept.
fn image_parts(req: &Value) -> (Vec<String>, usize) {
    let mut urls = Vec::new();
    let mut notes = 0;
    for m in messages(req) {
        let parts = m["content"].as_array().cloned().unwrap_or_default();
        urls.extend(parts.iter().filter_map(|p| p["image_url"]["url"].as_str().map(str::to_owned)));
        let text = parts.iter().filter_map(|p| p["text"].as_str()).chain(m["content"].as_str()).collect::<String>();
        notes += text.matches("no longer shown").count();
    }
    (urls, notes)
}

/// Regression: after a tool call the model ended with only thinking, and the reply was
/// blank. It's asked once for the reply; a second blank one is the answer.
#[test]
fn a_blank_reply_gets_one_nudge() {
    let h = harness(vec![call("echo", r#"{"text":"pong"}"#), Reply::Text(""), Reply::Text("Switched to dark.")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "pls do dark mode", |_, _| panic!("reads must not ask"));
    assert_eq!(view.error, Some(None));
    assert_eq!(view.reply().content, "Switched to dark.");
    let reqs = h.requests.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    let last = messages(&reqs[2]);
    assert!(last.last().unwrap()["content"].as_str().unwrap().contains("the user saw nothing"), "{last:?}");
    drop(reqs);
    // Blank twice: no third ask.
    let h = harness(vec![Reply::Text("")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "hi", |_, _| {});
    assert_eq!(view.error, Some(None));
    assert_eq!(h.requests.lock().unwrap().len(), 2);
}

/// Regression: a reply the server cut off at the output limit ended as if finished (or,
/// cut off while thinking, with nothing at all). It says it was cut off.
#[test]
fn a_reply_cut_off_at_the_output_limit_says_so() {
    let h = harness(vec![Reply::Cut("Here is the shader: fn scene(p")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "write a backdrop", |_, _| {});
    assert_eq!(view.error, Some(None));
    let content = &view.reply().content;
    assert!(content.starts_with("Here is the shader: fn scene(p\n\n(The reply was cut off"), "{content}");
    // A finished reply has no note.
    let h = harness(vec![Reply::Text("Done.")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    assert_eq!(run_turn(&mut c, "hi", |_, _| {}).reply().content, "Done.");
}

/// Regression: each round's reasoning ran straight on from the last ("…key dates.Let me
/// read…"). A later round's thinking starts a new paragraph.
#[test]
fn each_rounds_thinking_is_its_own_paragraph() {
    let script = vec![
        Reply::Reasoned("Let me check the dates.", Box::new(call("echo", r#"{"text":"1817"}"#))),
        Reply::Reasoned("Good, 1817 it is.", Box::new(Reply::Text("Done."))),
    ];
    let h = harness(script, "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "when?", |_, _| panic!("reads must not ask"));
    assert_eq!(view.reply().reasoning, "Let me check the dates.\n\nGood, 1817 it is.");
}

/// Regression: the reasoning before a tool call was dropped from the transcript, so on the
/// next round the model had lost its train of thought (and llama-server's cache missed from
/// there). It goes back on the assistant message, in the field the server sent it in.
#[test]
fn reasoning_goes_back_with_the_tool_calls() {
    let script = vec![
        Reply::Reasoned("Let me check the dates.", Box::new(call("echo", r#"{"text":"1817"}"#))),
        Reply::Reasoned("Good, 1817 it is.", Box::new(Reply::Text("Done."))),
    ];
    let h = harness(script, "echo", Access::Read);
    let (mut c, _) = client(&h);
    run_turn(&mut c, "when?", |_, _| panic!("reads must not ask"));
    let requests = h.requests.lock().unwrap().clone();
    let second = requests.iter().filter(|r| r.get("tools").is_some()).nth(1).expect("a second round");
    let messages = second["messages"].as_array().unwrap();
    let asked = messages.iter().find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some()).expect("the call");
    assert_eq!(asked["reasoning_content"], "Let me check the dates.");
    assert!(asked.get("reasoning").is_none());
}

/// Regression: a reply's "in" added up every request's prompt (each tool round reads the
/// conversation again), so it looked far bigger than the context. The context at the end
/// is recorded too: the last request's prompt and completion.
#[test]
fn a_reply_records_the_context_it_ended_with() {
    let h = harness(vec![call("echo", r#"{"text":"a"}"#), call("echo", r#"{"text":"b"}"#), Reply::Text("done")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let mut view = View::default();
    c.send(ClientMsg::SendMessage { text: "go".into(), attachments: vec![] });
    let mut stats = None;
    while stats.is_none() {
        let m = recv(&mut c);
        if let ServerMsg::EntryFinished { stats: s, .. } = &m {
            stats = Some(*s);
        }
        view.apply(m);
    }
    let s = stats.flatten().expect("stats");
    let _ = view;
    // Three requests ran; the fake server reports usage (10 in, 5 out) on its last one only.
    assert_eq!((s.model_calls, s.prompt_tokens, s.completion_tokens, s.context_tokens), (3, 10, 5, 15));
}

/// The window hears when YOLO is on (its badge), and not otherwise.
#[test]
fn the_state_says_when_yolo_is_on() {
    let state_of = |policy| {
        let (url, _) = fake_llm(vec![Reply::Text("hi")], "final answer");
        let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
        config.workspace = PathBuf::from("/ws");
        config.auto_title = false;
        config.detect_local = false;
        config.policy = policy;
        let engine = EngineHandle::spawn_with(config).unwrap();
        let mut c = engine.connect(Arc::new(|| {}));
        c.send(ClientMsg::hello("test"));
        loop {
            if let ServerMsg::State(s) = recv(&mut c) {
                return s.yolo;
            }
        }
    };
    assert!(state_of(Some(Policy::YOLO)));
    assert!(!state_of(Some(Policy::ALLOW_ALL)));
    assert!(!state_of(None));
}

#[test]
fn images_from_tools_reach_the_model_and_only_the_latest_stay() {
    // Ten looks, one per round (the last one again), then the answer.
    let mut script: Vec<Reply> = (0..9).map(|i| call("look", &format!(r#"{{"text":"img{i}"}}"#))).collect();
    script.push(call("look", r#"{"text":"img8"}"#));
    script.push(Reply::Text("seen"));
    let h = harness(script, "look", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "look at them", |_, _| panic!("reads must not ask"));
    assert_eq!(view.error, Some(None));
    assert_eq!(view.reply().content, "seen");
    // Looking again at the same image runs the tool again (it may have left the context).
    assert_eq!(h.runs.load(Ordering::SeqCst), 10);

    let reqs = h.requests.lock().unwrap();
    // After the first look: the tool result, then a user message carrying the image.
    let second = messages(&reqs[1]);
    let last = &second[second.len() - 1];
    assert_eq!(last["role"], "user");
    assert_eq!(second[second.len() - 2]["role"], "tool");
    assert_eq!(image_parts(&reqs[1]), (vec!["data:image/png;base64,img0".to_owned()], 0));
    // Past eight, the oldest go four at a time (so earlier messages change only every few
    // images), each leaving a note: the final request keeps the latest six.
    let (urls, notes) = image_parts(reqs.last().unwrap());
    let want: Vec<String> = (4..9).chain([8]).map(|i| format!("data:image/png;base64,img{i}")).collect();
    assert_eq!((urls, notes), (want, 4));
}

#[test]
fn approval_allow_runs_the_tool_and_reports_changes() {
    let h = harness(vec![call("write", r#"{"text":"x"}"#), Reply::Text("written")], "write", Access::Write);
    let (mut c, _) = client(&h);
    let mut asked = 0;
    let view = run_turn(&mut c, "write it", |step, c| {
        asked += 1;
        assert_eq!(h.runs.load(Ordering::SeqCst), 0, "must not run before approval");
        c.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Allow });
    });
    assert_eq!(asked, 1);
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);
    let step = &view.reply().steps[0];
    assert_eq!(step.status, StepStatus::Done);
    assert_eq!(step.changes, vec![FileChange::Created { path: "a.txt".into() }]);
    assert_eq!(view.reply().content, "written");
}

#[test]
fn approval_deny_tells_the_model() {
    let h = harness(vec![call("write", r#"{"text":"x"}"#), Reply::Text("ok, I won't")], "write", Access::Write);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "write it", |step, c| c.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Deny }));
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    assert_eq!(view.reply().steps[0].status, StepStatus::Denied);
    assert_eq!(view.error, Some(None));
    let reqs = h.requests.lock().unwrap();
    assert!(tool_results(&reqs[1])[0].contains("Not run: the user said no"));
}

#[test]
fn always_stops_asking_for_that_tool() {
    let h = harness(vec![call("write", r#"{"text":"1"}"#), call("write", r#"{"text":"2"}"#), Reply::Text("both done")], "write", Access::Write);
    let (mut c, _) = client(&h);
    let mut asked = 0;
    let view = run_turn(&mut c, "write twice", |step, c| {
        asked += 1;
        c.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Always });
    });
    assert_eq!(asked, 1);
    assert_eq!(h.runs.load(Ordering::SeqCst), 2);
    assert!(view.reply().steps.iter().all(|s| s.status == StepStatus::Done));
}

#[test]
fn cancel_while_waiting_denies_and_finishes() {
    let h = harness(vec![call("write", r#"{"text":"x"}"#)], "write", Access::Write);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "write it", |_, c| c.send(ClientMsg::Cancel));
    assert_eq!(view.error, Some(Some("stopped".into())));
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    assert_eq!(view.reply().steps[0].status, StepStatus::Denied);
    // The engine is free again.
    let (mut c2, entries) = client(&h);
    assert!(entries.last().unwrap().steps.iter().all(|s| s.status.finished()));
    c2.send(ClientMsg::Cancel);
}

#[test]
fn late_client_sees_pending_approval_and_can_answer_it() {
    let h = harness(vec![call("write", r#"{"text":"x"}"#), Reply::Text("done from phone")], "write", Access::Write);
    let (mut desktop, _) = client(&h);
    let view = run_turn(&mut desktop, "write it", |step, _| {
        // A phone connects now: the transcript carries the waiting step.
        let (mut phone, entries) = client(&h);
        let pending: Vec<u64> = entries.last().unwrap().pending_approvals().map(|s| s.id).collect();
        assert_eq!(pending, vec![step.id]);
        phone.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Allow });
        // A second, late answer is ignored.
        phone.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Deny });
    });
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);
    assert_eq!(view.reply().content, "done from phone");
    assert_eq!(view.reply().steps[0].status, StepStatus::Done);
}

#[test]
fn repeated_identical_calls_are_not_rerun_and_end_the_loop() {
    // The model asks for the same call forever.
    let h = harness(vec![call("echo", r#"{"text":"again"}"#)], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "loop", |_, _| {});
    assert_eq!(view.error, Some(None));
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);
    assert_eq!(view.reply().steps.len(), 1);
    assert_eq!(view.reply().content, "final answer");
    let reqs = h.requests.lock().unwrap();
    assert_eq!(reqs.len(), 1 + crate::limits::MAX_REPEATS + 1);
    assert!(reqs.last().unwrap().get("tools").is_none(), "tools are switched off after repeats");
    assert!(tool_results(&reqs[2]).last().unwrap().contains("already called echo"));
}

#[test]
fn the_tool_call_limit_follows_the_settings_and_can_be_lifted() {
    // `rounds` model replies of `per` calls each (all different), then the answer; every
    // result is 1 KB.
    let run = |limit: u32, rounds: usize, per: usize| {
        let mut script: Vec<Reply> =
            (0..rounds).map(|r| Reply::Calls((0..per).map(|i| ("echo".to_owned(), format!(r#"{{"text":"{r}-{i}"}}"#))).collect())).collect();
        script.push(Reply::Text("done"));
        let defaults = crate::Layer { max_tool_calls: Some(limit), ..Default::default() };
        let h = harness_defaults(script, "echo", Access::Read, Some("x".repeat(1024)), None, defaults);
        let (mut c, _) = client(&h);
        let view = run_turn(&mut c, "go", |_, _| {});
        let reqs = h.requests.lock().unwrap();
        let results: Vec<String> = reqs.iter().flat_map(tool_results).collect();
        let last = tool_results(reqs.last().unwrap()).last().cloned().unwrap_or_default();
        (h.runs.load(Ordering::SeqCst), last, view.reply().content.clone(), results.iter().any(|r| r.contains("budget")))
    };
    let (ran, last, _, _) = run(5, 1, 8);
    assert_eq!(ran, 5);
    assert!(last.contains("limit of 5 tool calls") && last.contains("Tool calls per turn"), "{last}");
    // No limit: three times the default, and 90 KB of results, past the default 60 KB
    // budget, none of them cut (compaction keeps the context in check instead).
    let (ran, _, answer, cut) = run(0, 3, 30);
    assert_eq!((ran, answer.as_str(), cut), (90, "done", false));
}

#[test]
fn tool_calls_are_capped_per_turn() {
    let n = crate::limits::MAX_CALLS + 3;
    let calls = (0..n).map(|i| ("echo".to_owned(), format!(r#"{{"text":"{i}"}}"#))).collect();
    let h = harness(vec![Reply::Calls(calls)], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(h.runs.load(Ordering::SeqCst), crate::limits::MAX_CALLS);
    assert_eq!(view.reply().steps.len(), crate::limits::MAX_CALLS);
    let reqs = h.requests.lock().unwrap();
    assert_eq!(reqs.len(), 2);
    let results = tool_results(&reqs[1]);
    assert_eq!(results.len(), n, "every call gets a result");
    assert!(results.last().unwrap().contains("limit of 30 tool calls"));
    assert!(reqs[1].get("tools").is_none());
    assert_eq!(view.reply().content, "final answer");
}

#[test]
fn malformed_arguments_and_unknown_tools_fail_visibly() {
    let calls = vec![("echo".to_owned(), r#"{"text": "#.to_owned()), ("nope".to_owned(), "{}".to_owned()), ("echo".to_owned(), "[1,2]".to_owned())];
    let h = harness(vec![Reply::Calls(calls), Reply::Text("sorry")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(h.runs.load(Ordering::SeqCst), 0);
    let steps = &view.reply().steps;
    assert_eq!(steps.len(), 3);
    assert!(steps.iter().all(|s| s.status == StepStatus::Failed));
    let reqs = h.requests.lock().unwrap();
    let results = tool_results(&reqs[1]);
    assert!(results[0].contains("not valid JSON"), "{}", results[0]);
    assert!(results[1].contains("no tool called \"nope\""));
    assert!(results[2].contains("JSON object"));
    assert_eq!(view.reply().content, "sorry");
}

#[test]
fn a_reply_the_server_cannot_parse_is_tried_again_with_a_note() {
    // llama-server answers a broken tool call with a 500 (or an error in the stream): the
    // turn goes on, the model is told why, and native tools stay on.
    let bad = "Failed to parse input at pos 12: <tool_call>{\"name\": \"echo\"";
    let h = harness(vec![Reply::Http(500, bad), Reply::StreamError(bad), call("echo", r#"{"text":"a"}"#), Reply::Text("Done.")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(view.error, Some(None), "the turn ended without an error");
    assert_eq!(h.runs.load(Ordering::SeqCst), 1);
    assert!(view.reply().content.ends_with("Done."), "{}", view.reply().content);
    let reqs = h.requests.lock().unwrap();
    assert_eq!(reqs.len(), 4);
    let last_user = |r: &Value| messages(r).iter().rev().find(|m| m["role"] == "user").map(|m| m["content"].to_string()).unwrap_or_default();
    assert!(!last_user(&reqs[0]).contains("couldn't read"));
    assert!(last_user(&reqs[1]).contains("couldn't read your last reply"), "{}", last_user(&reqs[1]));
    assert_eq!(last_user(&reqs[2]).matches("couldn't read").count(), 2, "one note per failure, on the same message");
    assert!(reqs.iter().all(|r| r.get("tools").is_some()), "a parse failure doesn't turn native tools off");
}

#[test]
fn a_server_that_keeps_failing_ends_the_turn_after_three_tries() {
    let h = harness(vec![Reply::StreamError("Failed to parse tool call")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    let error = view.error.flatten().unwrap_or_default();
    assert!(error.contains("tried 3 times"), "{error}");
    assert_eq!(h.requests.lock().unwrap().len(), 3);
}

#[test]
fn a_bad_request_is_not_tried_again() {
    let h = harness(vec![Reply::Http(400, "context too long")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert!(view.error.flatten().unwrap_or_default().contains("context too long"));
    assert_eq!(h.requests.lock().unwrap().len(), 1);
}

#[test]
fn big_output_is_capped() {
    let h = harness_with(vec![call("big", "{}"), Reply::Text("ok")], "big", Access::Read, Some("x".repeat(100_000)));
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(view.reply().steps[0].status, StepStatus::Done);
    let reqs = h.requests.lock().unwrap();
    let result = &tool_results(&reqs[1])[0];
    assert!(result.len() < crate::limits::MAX_OUTPUT + 200);
    assert!(result.contains("cut: showing 16384 of 100000 bytes"));
}

#[test]
fn turn_output_budget_is_shared_across_calls() {
    let calls = (0..6).map(|i| ("big".to_owned(), format!(r#"{{"n":{i}}}"#))).collect();
    let h = harness_with(vec![Reply::Calls(calls), Reply::Text("ok")], "big", Access::Read, Some("y".repeat(15_000)));
    let (mut c, _) = client(&h);
    run_turn(&mut c, "go", |_, _| {});
    let reqs = h.requests.lock().unwrap();
    let results = tool_results(&reqs[1]);
    let total: usize = results.iter().map(String::len).sum();
    assert!(total < crate::limits::TURN_OUTPUT_BUDGET + 6 * 200, "{total}");
    assert!(results[4].contains("budget is used up"));
}

#[test]
fn panicking_tool_fails_the_call_not_the_turn() {
    let h = harness(vec![call("boom", "{}"), Reply::Text("it broke")], "boom", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(view.error, Some(None));
    assert_eq!(view.reply().steps[0].status, StepStatus::Failed);
    assert_eq!(view.reply().content, "it broke");
    assert!(tool_results(&h.requests.lock().unwrap()[1])[0].starts_with("Error: the tool crashed"));
}

#[test]
fn text_before_tool_calls_is_kept_and_separated() {
    let h = harness(vec![Reply::Mixed("Let me check.", "echo", r#"{"text":"a"}"#), Reply::Text("Done.")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "go", |_, _| {});
    assert_eq!(view.reply().content, "Let me check.\n\nDone.");
    assert_eq!(view.reply().steps[0].at, "Let me check.".len());
    let reqs = h.requests.lock().unwrap();
    let second = messages(&reqs[1]);
    assert_eq!(second[second.len() - 2]["content"], "Let me check.");
}

#[test]
fn later_turns_send_only_final_text() {
    let h = harness(vec![call("echo", r#"{"text":"a"}"#), Reply::Text("First.")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    run_turn(&mut c, "one", |_, _| {});
    run_turn(&mut c, "two", |_, _| {});
    let reqs = h.requests.lock().unwrap();
    let roles: Vec<String> = messages(reqs.last().unwrap()).iter().map(|m| m["role"].as_str().unwrap_or("").to_owned()).collect();
    assert_eq!(roles, ["system", "user", "assistant", "user"]);
}

#[test]
fn approval_card_then_undo_the_turn() {
    use byob_protocol::{NoticeLevel, Preview};
    let ws = tempfile::tempdir().unwrap();
    std::fs::write(ws.path().join("old.txt"), "one\ntwo\n").unwrap();
    let (url, _) = fake_llm(
        vec![
            call("write_file", r#"{"path":"todo.md","content":"- [ ] eggs\n"}"#),
            call("write_file", r#"{"path":"old.txt","content":"one\nTWO\n"}"#),
            Reply::Text("done"),
        ],
        "done",
    );
    let config = EngineConfig {
        inference: InferenceConfig { base_url: url, ..Default::default() },
        workspace: ws.path().to_path_buf(),
        tools: byob_tools::builtin(),
        policy: None,
        defaults: crate::Layer::default(),
        scoped_keys: Default::default(),
        workspaces_root: None,
        register_workspace: false,
        system_prompt: crate::turn::DEFAULT_SYSTEM_PROMPT.into(),
        paths: None,
        auto_title: false,
        storage: byob_store::StorageKind::default(),
        chats_folder: None,
        adapt: crate::AdaptOptions { probe: false, ..Default::default() },
        compaction: crate::CompactOptions::default(),
        agents: Vec::new(),
        models: Default::default(),
        profiles: Default::default(),
        profile_keys: Default::default(),
        roles: Default::default(),
        subagents: Default::default(),
        onboarded: false,
        detect_local: false,
        envs: None,
        plugins: None,
        channels: Default::default(),
        artifact_types: Default::default(),
        clock: crate::system_clock(),
        review_timeout: crate::review::DEFAULT_TIMEOUT,
        seitan_relay: None,
    };
    let h = Harness { engine: EngineHandle::spawn_with(config).unwrap(), requests: Arc::default(), runs: Arc::default() };
    let (mut c, _) = client(&h);
    let mut cards = Vec::new();
    let view = run_turn(&mut c, "make a todo", |step, c| {
        cards.push(step.clone());
        c.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Allow });
    });
    // cards ask in the present tense and carry a readable preview
    assert_eq!(cards[0].title, "Write todo.md");
    assert!(matches!(&cards[0].preview, Some(Preview::Write { path, replaces: false, .. }) if path == "todo.md"), "{:?}", cards[0].preview);
    assert!(matches!(&cards[1].preview, Some(Preview::Write { replaces: true, lines, .. }) if lines.len() == 3), "{:?}", cards[1].preview);
    // finished rows say what happened
    let titles: Vec<_> = view.reply().steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Wrote todo.md", "Wrote old.txt"]);
    let entry = view.reply().id;

    // a late client sees the reply as undoable
    let (mut late, entries) = client(&h);
    assert!(entries.last().unwrap().undoable);
    late.send(ClientMsg::Undo { entry });
    let mut notice = None;
    let mut flags = None;
    while notice.is_none() || flags.is_none() {
        match recv(&mut late) {
            ServerMsg::Notice { level, text } => notice = Some((level, text)),
            ServerMsg::EntryUndo { id, undoable, undone } => flags = Some((id, undoable, undone)),
            _ => {}
        }
    }
    assert_eq!(notice.as_ref().map(|n| n.0), Some(NoticeLevel::Info), "{notice:?}");
    assert_eq!(flags, Some((entry, false, true)));
    assert!(!ws.path().join("todo.md").exists());
    assert_eq!(std::fs::read_to_string(ws.path().join("old.txt")).unwrap(), "one\ntwo\n");
    // twice is refused
    late.send(ClientMsg::Undo { entry });
    assert!(matches!(recv(&mut late), ServerMsg::Notice { level: NoticeLevel::Error, .. }));
}

/// Switch `c` to a new, empty chat.
fn new_chat(c: &mut LocalConnection) {
    c.send(ClientMsg::NewChat { workspace: None });
    while !matches!(recv(c), ServerMsg::Transcript { .. }) {}
}

fn answer_with(answer: ApprovalAnswer) -> impl FnMut(&Step, &mut LocalConnection) {
    move |step, c| c.send(ClientMsg::Approve { step: step.id, answer })
}

#[test]
fn always_allow_is_per_chat_or_global_and_survives_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let w = |n: &str| call("write", &format!(r#"{{"text":"{n}"}}"#));
    let script = vec![w("1"), Reply::Text("ok1"), w("2"), Reply::Text("ok2"), w("3"), Reply::Text("ok3")];
    let h = harness_at(script, "write", Access::Write, None, Some(paths.clone()));
    let (mut c, _) = client(&h);
    run_turn(&mut c, "one", answer_with(ApprovalAnswer::Always));
    // Same chat: no question.
    let view = run_turn(&mut c, "two", |_, _| panic!("granted for this chat"));
    assert_eq!(view.reply().content, "ok2");
    // Another chat: asked again; this time for every chat.
    new_chat(&mut c);
    let mut asked = 0;
    let mut everywhere = answer_with(ApprovalAnswer::AlwaysEverywhere);
    run_turn(&mut c, "three", |s, c| {
        asked += 1;
        everywhere(s, c);
    });
    assert_eq!(asked, 1);
    assert_eq!(h.runs.load(Ordering::SeqCst), 3);

    // After a restart the global grant still holds, in a brand-new chat.
    let h2 = harness_at(vec![w("4"), Reply::Text("ok4")], "write", Access::Write, None, Some(paths));
    let (mut c2, entries) = client(&h2);
    // The most recent chat is restored with its steps and file changes.
    assert_eq!(entries.len(), 2);
    let step = &entries[1].steps[0];
    assert_eq!((step.status, step.changes.len()), (StepStatus::Done, 1));
    new_chat(&mut c2);
    let view = run_turn(&mut c2, "four", |_, _| panic!("granted everywhere"));
    assert_eq!(view.reply().content, "ok4");
}

fn artifact_engine(script: Vec<Reply>, workspace: &std::path::Path, paths: byob_store::Paths) -> (EngineHandle, Requests) {
    let (url, requests) = fake_llm(script, "final answer");
    let mut tools = Registry::default();
    tools.register(Arc::new(byob_tools::CreateArtifact::default()));
    tools.register(Arc::new(byob_tools::UpdateArtifact::default()));
    let config = EngineConfig {
        inference: InferenceConfig { base_url: url, ..Default::default() },
        workspace: workspace.to_path_buf(),
        tools,
        policy: None,
        defaults: crate::Layer::default(),
        scoped_keys: Default::default(),
        workspaces_root: None,
        register_workspace: false,
        system_prompt: crate::turn::DEFAULT_SYSTEM_PROMPT.into(),
        paths: Some(paths),
        auto_title: false,
        storage: byob_store::StorageKind::default(),
        chats_folder: None,
        adapt: crate::AdaptOptions::default(),
        compaction: crate::CompactOptions::default(),
        agents: Vec::new(),
        models: Default::default(),
        profiles: Default::default(),
        profile_keys: Default::default(),
        roles: Default::default(),
        subagents: Default::default(),
        onboarded: false,
        detect_local: false,
        envs: None,
        plugins: None,
        channels: Default::default(),
        artifact_types: Default::default(),
        clock: crate::system_clock(),
        review_timeout: crate::review::DEFAULT_TIMEOUT,
        seitan_relay: None,
    };
    (EngineHandle::spawn_with(config).unwrap(), requests)
}

/// Run a turn, also collecting the artifact updates that came with it.
fn artifact_turn(c: &mut LocalConnection, text: &str) -> (View, Vec<byob_protocol::Artifact>) {
    let mut view = View::default();
    let mut updated = Vec::new();
    c.send(ClientMsg::SendMessage { text: text.into(), attachments: vec![] });
    while view.error.is_none() {
        match recv(c) {
            ServerMsg::ArtifactUpdated(a) => updated.push(a),
            other => view.apply(other),
        }
    }
    (view, updated)
}

fn artifact_file(c: &mut LocalConnection) -> ServerMsg {
    loop {
        let m = recv(c);
        if matches!(m, ServerMsg::ArtifactFile { .. }) {
            return m;
        }
    }
}

#[test]
fn artifacts_are_created_versioned_served_and_restored() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let html = r#"{"title":"Calc","filename":"calc.html","content":"<button style=\"color:red\">Go</button>"}"#;
    let (engine, _) = artifact_engine(vec![call("create_artifact", html), Reply::Text("Made it")], ws.path(), paths.clone());
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    // Auto-allowed: no approval card.
    let (view, updated) = artifact_turn(&mut c, "make a calculator");
    let step = &view.reply().steps[0];
    assert_eq!(step.status, StepStatus::Done, "{}", step.detail);
    assert_eq!(updated.len(), 1);
    let a = &updated[0];
    assert_eq!((a.kind, a.versions.len()), (byob_protocol::ArtifactKind::Html, 1));
    assert_eq!(step.artifacts, vec![byob_protocol::ArtifactRef { id: a.id.clone(), version: 1 }]);
    // The client can fetch it; unknown ids are refused.
    c.send(ClientMsg::GetArtifact { id: a.id.clone(), version: 1 });
    let ServerMsg::ArtifactFile { data: Some(data), .. } = artifact_file(&mut c) else { panic!("no file") };
    assert_eq!(byob_protocol::media::decode(&data).unwrap(), br#"<button style="color:red">Go</button>"#);
    c.send(ClientMsg::GetArtifact { id: "nope".into(), version: 1 });
    assert!(matches!(artifact_file(&mut c), ServerMsg::ArtifactFile { data: None, error: Some(_), .. }));
    drop(c);
    drop(engine);

    // After a restart: the step still points at the artifact, the list comes with the
    // chat, the model is told about it, and an edit makes version 2.
    let edit = format!(r#"{{"id":"{}","edits":[{{"find":"color:red","replace":"color:blue"}}],"note":"blue"}}"#, a.id);
    let (engine, requests) = artifact_engine(vec![Reply::Calls(vec![("update_artifact".into(), edit)]), Reply::Text("Done")], ws.path(), paths);
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    let mut entries = Vec::new();
    let listed = loop {
        match recv(&mut c) {
            ServerMsg::Transcript { entries: e } => entries = e,
            ServerMsg::Artifacts { artifacts, .. } => break artifacts,
            _ => {}
        }
    };
    assert_eq!(listed, vec![a.clone()]);
    assert_eq!(entries[1].steps[0].artifacts, vec![byob_protocol::ArtifactRef { id: a.id.clone(), version: 1 }]);
    let (view, updated) = artifact_turn(&mut c, "make the button blue");
    assert_eq!(view.reply().steps[0].status, StepStatus::Done, "{}", view.reply().steps[0].detail);
    assert_eq!(updated[0].versions.iter().map(|v| v.n).collect::<Vec<_>>(), vec![1, 2]);
    // The chat's artifacts come with the user's message, not in the system prompt.
    let req = requests.lock().unwrap()[0].clone();
    let user = crate::extensions_tests::last_user(&req);
    assert!(user.contains(&format!("{}: \"Calc\" (app, v1, calc.html)", a.id)) && user.ends_with("make the button blue"), "{user}");
    assert!(!crate::extensions_tests::system(&req).contains("calc.html"));
    c.send(ClientMsg::GetArtifact { id: a.id.clone(), version: 2 });
    let ServerMsg::ArtifactFile { data: Some(data), .. } = artifact_file(&mut c) else { panic!("no file") };
    assert_eq!(byob_protocol::media::decode(&data).unwrap(), br#"<button style="color:blue">Go</button>"#);
}

/// An SVG artifact is text with a picture: a client that shows pictures gets its source and a
/// PNG of it; an older client (no `artifact_pictures` cap) gets a text artifact and its
/// source only, in the message it always knew.
#[test]
fn svg_artifacts_come_with_a_picture_only_for_clients_that_show_one() {
    use byob_protocol::version::{CAP_PICTURES, PROTOCOL_MAJOR, client_caps};
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let svg = "<svg xmlns='http://www.w3.org/2000/svg' width='20' height='10'><rect width='20' height='10' fill='red'/></svg>";
    let args = serde_json::json!({"title": "Logo", "filename": "logo.svg", "content": svg}).to_string();
    let (engine, _) = artifact_engine(vec![call("create_artifact", &args), Reply::Text("Made it")], ws.path(), paths);
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let (view, updated) = artifact_turn(&mut c, "draw a logo");
    assert_eq!(view.reply().steps[0].status, StepStatus::Done, "{}", view.reply().steps[0].detail);
    let a = &updated[0];
    assert_eq!((a.kind, a.content_type()), (byob_protocol::ArtifactKind::Text, byob_protocol::artifact::TYPE_SVG));
    c.send(ClientMsg::GetArtifact { id: a.id.clone(), version: 1 });
    let ServerMsg::ArtifactFile { data: Some(data), picture: Some(picture), .. } = artifact_file(&mut c) else { panic!("no picture") };
    assert_eq!(byob_protocol::media::decode(&data).unwrap(), svg.as_bytes());
    let png = byob_protocol::media::decode(&picture.data.unwrap()).unwrap();
    let img = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!((img.width(), img.height()), (512, 256));
    assert_eq!(img.get_pixel(256, 128).0, [255, 0, 0, 255]);

    let mut old = engine.connect(Arc::new(|| {}));
    let caps = client_caps().into_iter().filter(|c| c != CAP_PICTURES).collect();
    old.send(ClientMsg::Hello { protocol: PROTOCOL_MAJOR, minor: 26, client: "old".into(), caps });
    let listed = loop {
        if let ServerMsg::Artifacts { artifacts, .. } = recv(&mut old)
            && !artifacts.is_empty()
        {
            break artifacts;
        }
    };
    assert_eq!(listed[0].kind, byob_protocol::ArtifactKind::Text, "shown as source by clients that don't know SVGs");
    old.send(ClientMsg::GetArtifact { id: a.id.clone(), version: 1 });
    let file = artifact_file(&mut old);
    assert!(!file.to_json().contains("picture"), "{}", file.to_json());
    let ServerMsg::ArtifactFile { data: Some(data), picture: None, .. } = file else { panic!("no file") };
    assert_eq!(byob_protocol::media::decode(&data).unwrap(), svg.as_bytes());
}

/// Send `text` with `attachments` and wait for the reply to end.
fn attached_turn(c: &mut LocalConnection, text: &str, attachments: Vec<String>) -> View {
    let mut view = View::default();
    c.send(ClientMsg::SendMessage { text: text.into(), attachments });
    while view.error.is_none() {
        view.apply(recv(c));
    }
    view
}

/// The user messages of the turn requests (those offering tools), as sent.
fn user_messages(requests: &Requests) -> Vec<Vec<Value>> {
    let reqs = requests.lock().unwrap();
    reqs.iter().filter(|r| r.get("tools").is_some()).map(|r| messages(r).into_iter().filter(|m| m["role"] == "user").collect()).collect()
}

/// Where `name` ended up under `root`.
fn find_file(root: &std::path::Path, name: &str) -> Option<PathBuf> {
    for e in std::fs::read_dir(root).ok()?.flatten() {
        let p = e.path();
        if p.is_dir() {
            if let Some(found) = find_file(&p, name) {
                return Some(found);
            }
        } else if p.file_name().is_some_and(|n| n == name) {
            return Some(p);
        }
    }
    None
}

/// Regression (#5): a pasted image is kept with its message. Later turns, and turns after a
/// restart, send it again exactly as first sent (the model still sees it, and the request
/// is the same up to the new message, so the server's prompt cache holds); the transcript
/// shows it again after the restart. If the file goes, the turn still runs, with a note.
#[test]
fn attached_images_go_to_the_model_again_after_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let (engine, requests) = artifact_engine(vec![Reply::Text("A red square.")], ws.path(), paths.clone());
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let mut png = Vec::new();
    let img = image::RgbImage::from_pixel(8, 8, image::Rgb([200, 0, 0]));
    image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    let data = byob_protocol::media::encode(&png);
    c.send(ClientMsg::Upload { upload: 1, name: "shot.png".into(), size: png.len() as u64, offset: 0, data, done: true });
    let path = loop {
        if let ServerMsg::Uploaded { attachment, error, .. } = recv(&mut c) {
            break attachment.unwrap_or_else(|| panic!("{error:?}")).path;
        }
    };
    assert_eq!(attached_turn(&mut c, "what is this?", vec![path.clone()]).error, Some(None));
    assert_eq!(attached_turn(&mut c, "and its color?", vec![]).error, Some(None));
    let sent = user_messages(&requests);
    let first = sent[0][0].clone();
    let parts = first["content"].as_array().cloned().unwrap_or_default();
    assert!(parts.iter().any(|p| p["image_url"]["url"].as_str().is_some_and(|u| u.starts_with("data:image/"))), "{first}");
    // The next turn sends the message as it was: the whole request up to the new message
    // (system prompt, the message, the reply) is the one before it.
    let turns = turn_requests(&requests);
    assert_prefix(&turns[0], &turns[1]);
    assert_eq!(messages(&turns[1])[2]["content"], "A red square.");
    let before = turns[1].clone();
    drop(c);
    drop(engine);

    // After a restart: the transcript shows the attachment, and the model gets it again.
    let (engine, requests) = artifact_engine(vec![Reply::Text("Still red.")], ws.path(), paths.clone());
    let mut c = engine.connect(Arc::new(|| {}));
    let entries = client_entries(&mut c);
    assert_eq!(entries[0].attachments.iter().map(|a| (a.path.as_str(), a.kind)).collect::<Vec<_>>(), [(path.as_str(), byob_protocol::MediaKind::Image)]);
    assert_eq!(attached_turn(&mut c, "remind me what I sent?", vec![]).error, Some(None));
    let sent = user_messages(&requests);
    assert_eq!(sent[0][0], first, "the rebuilt request differs from the original");
    assert_eq!(sent[0].len(), 3);
    assert_prefix(&before, &turn_requests(&requests)[0]);

    // The file is gone: the turn still runs; the model is told.
    let file = find_file(ws.path(), "shot.png").or_else(|| find_file(dir.path(), "shot.png")).unwrap();
    std::fs::remove_file(file).unwrap();
    assert_eq!(attached_turn(&mut c, "and now?", vec![]).error, Some(None));
    let sent = user_messages(&requests);
    let gone = &sent[1][0];
    assert!(gone["content"].as_str().is_some_and(|t| t.contains("shot.png") && t.contains("no longer in the workspace")), "{gone}");
}

/// The turn requests (those offering tools), as sent.
fn turn_requests(requests: &Requests) -> Vec<Value> {
    requests.lock().unwrap().iter().filter(|r| r.get("tools").is_some()).cloned().collect()
}

/// `after`'s messages start with all of `before`'s.
fn assert_prefix(before: &Value, after: &Value) {
    let (b, a) = (messages(before), messages(after));
    assert!(a.len() > b.len(), "{} messages after {}", a.len(), b.len());
    assert_eq!(a[..b.len()], b[..], "the request changed before the new message");
}

/// Say hello on `c` and return the transcript of the chat it opens.
fn client_entries(c: &mut LocalConnection) -> Vec<Entry> {
    hello_with_usage(c).0
}

/// Say hello on `c`: the transcript of the chat it opens, and how full its context is.
fn hello_with_usage(c: &mut LocalConnection) -> (Vec<Entry>, Option<byob_protocol::ChatUsage>) {
    c.send(ClientMsg::hello("test"));
    let (mut entries, mut usage) = (Vec::new(), None);
    loop {
        match recv(c) {
            ServerMsg::Transcript { entries: e } => entries = e,
            ServerMsg::Usage(u) => usage = Some(u),
            ServerMsg::Artifacts { .. } => return (entries, usage),
            _ => {}
        }
    }
}

/// Regression: the context meter's estimate and `/compact` used the history without earlier
/// messages' images, which go to the model again since #5: the estimate left them out, and
/// the summary didn't know they were there.
#[test]
fn estimates_and_compaction_count_earlier_images() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let (engine, _) = artifact_engine(vec![Reply::Text("A red square.")], ws.path(), paths.clone());
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let mut png = Vec::new();
    image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(8, 8, image::Rgb([200, 0, 0])))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let data = byob_protocol::media::encode(&png);
    c.send(ClientMsg::Upload { upload: 1, name: "shot.png".into(), size: png.len() as u64, offset: 0, data, done: true });
    let path = loop {
        if let ServerMsg::Uploaded { attachment, error, .. } = recv(&mut c) {
            break attachment.unwrap_or_else(|| panic!("{error:?}")).path;
        }
    };
    assert_eq!(attached_turn(&mut c, "what is this?", vec![path]).error, Some(None));
    drop(c);
    drop(engine);
    let file = find_file(ws.path(), "shot.png").or_else(|| find_file(dir.path(), "shot.png")).unwrap();
    // After a restart the meter estimates the next request: with the image, then without.
    let estimate = || {
        let (engine, _) = artifact_engine(vec![Reply::Text("ok")], ws.path(), paths.clone());
        let mut c = engine.connect(Arc::new(|| {}));
        let usage = hello_with_usage(&mut c).1.expect("a usage report");
        assert!(usage.estimated);
        usage.context_used
    };
    let with_image = estimate();
    let aside = file.with_extension("moved");
    std::fs::rename(&file, &aside).unwrap();
    let without = estimate();
    assert!(with_image >= without + 800, "the image isn't in the estimate: {with_image} vs {without} without it");
    std::fs::rename(&aside, &file).unwrap();
    // /compact: the summarizer hears about the image.
    let (engine, requests) = artifact_engine(vec![Reply::Text("ok")], ws.path(), paths.clone());
    let mut c = engine.connect(Arc::new(|| {}));
    client_entries(&mut c);
    c.send(ClientMsg::SendMessage { text: "/compact".into(), attachments: vec![] });
    while !matches!(recv(&mut c), ServerMsg::Compacted(_)) {}
    let summary = requests.lock().unwrap().iter().find(|r| r.get("tools").is_none()).cloned().expect("a summary request");
    assert!(summary.to_string().contains("[1 image(s) attached]"), "{summary}");
}

/// The model makes an app that needs the web with network: true; the user switches it off
/// and on from the pane (the viewers get the artifact again each time); a document can't
/// have it, and asking says why.
#[test]
fn an_html_app_gets_internet_access_from_the_model_or_the_user() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let html = r#"{"title":"Rates","filename":"rates.html","content":"<script>fetch('https://api.example.com')</script>","network":true}"#;
    let doc = r##"{"title":"Notes","filename":"notes.md","content":"# hi"}"##;
    let (engine, _) = artifact_engine(
        vec![Reply::Calls(vec![("create_artifact".into(), html.into()), ("create_artifact".into(), doc.into())]), Reply::Text("Made them")],
        ws.path(),
        paths,
    );
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let (_, updated) = artifact_turn(&mut c, "live exchange rates, and a note");
    let app = updated.iter().find(|a| a.filename == "rates.html").unwrap().clone();
    let note = updated.iter().find(|a| a.filename == "notes.md").unwrap().clone();
    assert!(app.network && !note.network);
    let switched = |c: &mut LocalConnection| loop {
        match recv(c) {
            ServerMsg::ArtifactUpdated(a) => return Ok(a),
            ServerMsg::Notice { text, .. } => return Err(text),
            _ => {}
        }
    };
    c.send(ClientMsg::SetArtifactNetwork { id: app.id.clone(), on: false });
    let off = switched(&mut c).unwrap();
    assert!(!off.network && off.versions == app.versions, "the same versions: {off:?}");
    c.send(ClientMsg::SetArtifactNetwork { id: app.id.clone(), on: true });
    assert!(switched(&mut c).unwrap().network);
    c.send(ClientMsg::SetArtifactNetwork { id: note.id.clone(), on: true });
    assert!(switched(&mut c).unwrap_err().contains("only HTML apps"));
    c.send(ClientMsg::SetArtifactNetwork { id: "nope".into(), on: true });
    assert!(switched(&mut c).is_err());
}

// The same tests on the folder backend.
crate::test_store::folder_too!(
    tool_call_then_answer,
    approval_allow_runs_the_tool_and_reports_changes,
    approval_deny_tells_the_model,
    always_stops_asking_for_that_tool,
    cancel_while_waiting_denies_and_finishes,
    late_client_sees_pending_approval_and_can_answer_it,
    repeated_identical_calls_are_not_rerun_and_end_the_loop,
    tool_calls_are_capped_per_turn,
    malformed_arguments_and_unknown_tools_fail_visibly,
    big_output_is_capped,
    turn_output_budget_is_shared_across_calls,
    panicking_tool_fails_the_call_not_the_turn,
    text_before_tool_calls_is_kept_and_separated,
    later_turns_send_only_final_text,
    approval_card_then_undo_the_turn,
    always_allow_is_per_chat_or_global_and_survives_restarts,
    artifacts_are_created_versioned_served_and_restored,
);

/// A tool that asks the user a question while it runs and reports the answer; with
/// `confirm`, a call a person must approve every time.
struct Questioner {
    name: &'static str,
    confirm: bool,
}

impl Tool for Questioner {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: self.name.into(), description: "test".into(), parameters: json!({"type":"object"}) }
    }
    fn title(&self, _args: &Value) -> String {
        self.name.into()
    }
    fn access(&self, _args: &Value) -> Access {
        Access::Execute
    }
    fn always_ask(&self, _args: &Value) -> Option<String> {
        self.confirm.then(|| "installs system-wide".to_owned())
    }
    fn run(&self, _args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        if self.confirm {
            return ToolOutput::ok("installed");
        }
        let q = byob_tools::Question {
            title: "Load the dev shell".into(),
            text: "it may take minutes".into(),
            warning: None,
            access: Access::Execute,
            always_ask: false,
        };
        ToolOutput::ok(format!("answer: {:?}", ctx.ask(&q)))
    }
}

fn question_engine(script: Vec<Reply>, policy: Policy) -> (EngineHandle, Requests) {
    let (url, requests) = fake_llm(script, "final answer");
    let mut tools = Registry::default();
    tools.register(Arc::new(Questioner { name: "load", confirm: false }));
    tools.register(Arc::new(Questioner { name: "brew", confirm: true }));
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = PathBuf::from("/ws");
    config.tools = tools;
    config.policy = Some(policy);
    config.auto_title = false;
    config.detect_local = false;
    (EngineHandle::spawn_with(config).unwrap(), requests)
}

fn hello(engine: &EngineHandle) -> LocalConnection {
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Transcript { .. }) {}
    c
}

/// Records actions; fails `RemoveContainer`.
#[derive(Default)]
struct FakeEnvs(Mutex<Vec<byob_protocol::EnvAction>>);

impl byob_tools::EnvControl for FakeEnvs {
    fn describe(&self, ws: &std::path::Path, plan: &byob_tools::EnvPlan) -> byob_protocol::WorkspaceEnv {
        let n = self.0.lock().unwrap().len();
        let container = byob_protocol::ContainerEnv { use_container: plan.container, ..Default::default() };
        byob_protocol::WorkspaceEnv { workspace: ws.display().to_string(), project_files: vec![format!("seen {n}")], container, ..Default::default() }
    }
    fn apply(&self, _ws: &std::path::Path, action: &byob_protocol::EnvAction) -> Result<String, String> {
        self.0.lock().unwrap().push(action.clone());
        if *action == byob_protocol::EnvAction::RemoveContainer { Err("daemon down".into()) } else { Ok("done".into()) }
    }
    fn support(&self) -> byob_protocol::EnvSupport {
        byob_protocol::EnvSupport { runtime: Some("docker".into()), ..Default::default() }
    }
    fn check_containers(&self) -> Result<String, String> {
        Err("Docker isn't running".into())
    }
    fn forget(&self, _ws: &std::path::Path) -> Result<String, String> {
        Ok("forgot".into())
    }
}

#[test]
fn clients_see_and_change_the_workspace_environment() {
    let (url, _) = fake_llm(vec![], "x");
    let fake = Arc::new(FakeEnvs::default());
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = PathBuf::from("/ws");
    config.detect_local = false;
    config.envs = Some(Arc::clone(&fake) as Arc<dyn byob_tools::EnvControl>);
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let mut ask = |action: Option<byob_protocol::EnvAction>| {
        c.send(ClientMsg::WorkspaceEnv { action, workspace: None });
        loop {
            if let ServerMsg::WorkspaceEnv(env) = recv(&mut c) {
                return env;
            }
        }
    };
    let env = ask(None);
    assert_eq!((env.workspace.as_str(), env.project_files[0].as_str(), env.message), ("/ws", "seen 0", None));
    let env = ask(Some(byob_protocol::EnvAction::ProjectEnv { load: Some(false) }));
    assert_eq!((env.project_files[0].as_str(), env.message.as_deref(), env.failed), ("seen 1", Some("done"), false));
    let env = ask(Some(byob_protocol::EnvAction::RemoveContainer));
    assert_eq!((env.message.as_deref(), env.failed), (Some("daemon down"), true));
}

#[test]
fn a_tool_can_ask_and_grants_never_answer_for_the_user() {
    let script = vec![call("load", r#"{"n":1}"#), call("load", r#"{"n":2}"#), Reply::Text("done")];
    let (engine, requests) = question_engine(script, Policy::default());
    let mut c = hello(&engine);
    let mut cards: Vec<Step> = Vec::new();
    run_turn(&mut c, "go", |step, c| {
        cards.push(step.clone());
        let answer = match cards.len() {
            1 => ApprovalAnswer::Always, // the first call, granted for this chat
            2 => ApprovalAnswer::Allow,  // its question
            _ => ApprovalAnswer::Deny,   // the second call's question: asked again despite the grant
        };
        c.send(ClientMsg::Approve { step: step.id, answer });
    });
    assert_eq!(cards.len(), 3, "{cards:?}");
    assert!(cards[0].ask.is_none() && cards[1].ask.is_some() && cards[2].ask.is_some());
    let q = cards[1].ask.as_ref().unwrap();
    assert!(!q.always && q.text == "it may take minutes" && cards[1].title == "Load the dev shell");
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert_eq!(results, vec!["answer: Yes".to_owned(), "answer: No".to_owned()]);
}

#[test]
fn auto_approve_answers_questions_but_not_must_confirm_calls() {
    let all = Policy { read: Rule::Allow, write: Rule::Allow, network: Rule::Allow, execute: Rule::Allow, yolo: false, reviewed: false };
    let script = vec![call("load", "{}"), call("brew", r#"{"n":1}"#), call("brew", r#"{"n":2}"#), Reply::Text("done")];
    let (engine, requests) = question_engine(script, all);
    let mut c = hello(&engine);
    let mut cards: Vec<Step> = Vec::new();
    let view = run_turn(&mut c, "go", |step, c| {
        cards.push(step.clone());
        let answer = if cards.len() == 1 { ApprovalAnswer::AlwaysEverywhere } else { ApprovalAnswer::Deny };
        c.send(ClientMsg::Approve { step: step.id, answer });
    });
    // Only the two brew calls asked, each with the warning, and "always" didn't stick.
    assert_eq!(cards.len(), 2, "{cards:?}");
    for card in &cards {
        assert_eq!(card.tool, "brew");
        let ask = card.ask.as_ref().unwrap();
        assert!(ask.always && ask.warning.as_deref() == Some("installs system-wide"));
    }
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert_eq!(results[0], "answer: AutoYes");
    assert_eq!(results[1], "installed");
    assert!(results[2].starts_with("Not run: the user said no"), "{}", results[2]);
    assert!(view.reply().steps.iter().any(|s| s.status == StepStatus::Denied));
}

/// `ask_user` puts a question card up (even with `--auto-approve`); the user's choice or
/// own text is the tool's result, Skip says so, and only question cards take answers.
#[test]
fn ask_user_waits_for_the_users_answer() {
    let all = Policy { read: Rule::Allow, write: Rule::Allow, network: Rule::Allow, execute: Rule::Allow, yolo: false, reviewed: false };
    let script = vec![
        call("ask_user", r#"{"question":"Which units?","options":["Metric","Imperial"]}"#),
        call("ask_user", r#"{"question":"Anything else?"}"#),
        call("ask_user", r#"{"question":"Sure?"}"#),
        Reply::Text("done"),
    ];
    let (url, requests) = fake_llm(script, "final answer");
    let mut tools = Registry::default();
    tools.register(Arc::new(byob_tools::AskUser));
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = PathBuf::from("/ws");
    config.tools = tools;
    config.policy = Some(all);
    config.auto_title = false;
    config.detect_local = false;
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let mut cards: Vec<Step> = Vec::new();
    let view = run_turn(&mut c, "go", |step, c| {
        cards.push(step.clone());
        match cards.len() {
            1 => {
                // An empty answer, or one for a step that isn't waiting, changes nothing.
                c.send(ClientMsg::AnswerQuestion { step: step.id, text: "  ".into() });
                c.send(ClientMsg::AnswerQuestion { step: step.id + 1000, text: "x".into() });
                c.send(ClientMsg::AnswerQuestion { step: step.id, text: "Metric".into() });
                c.send(ClientMsg::AnswerQuestion { step: step.id, text: "Imperial".into() }); // too late
            }
            2 => c.send(ClientMsg::AnswerQuestion { step: step.id, text: "Use kg".into() }),
            _ => c.send(ClientMsg::Approve { step: step.id, answer: ApprovalAnswer::Deny }),
        }
    });
    assert_eq!(cards.len(), 3, "{cards:?}");
    let choice = cards[0].ask.as_ref().and_then(|a| a.choice.clone()).unwrap();
    assert_eq!(choice.options, ["Metric", "Imperial"]);
    assert!(choice.free_text && cards[0].ask.as_ref().unwrap().always);
    assert_eq!(cards[0].title, "Which units?");
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert_eq!(results[0], "The user answered: Metric");
    assert_eq!(results[1], "The user answered: Use kg");
    assert!(results[2].starts_with("The user skipped"), "{}", results[2]);
    // The question steps keep the answer for the transcript.
    let answered: Vec<Option<String>> =
        view.reply().steps.iter().filter_map(|s| s.ask.as_ref().and_then(|a| a.choice.as_ref())).map(|c| c.answer.clone()).collect();
    assert_eq!(answered, [Some("Metric".to_owned()), Some("Use kg".to_owned()), None]);
}

/// Deleting a chat keeps what it made: the Library still lists it (marked as from a deleted
/// chat) and serves its file; deleting the thing itself is a separate choice.
#[test]
fn deleting_a_chat_keeps_its_artifacts_until_you_delete_them() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let md = r##"{"title":"Notes","filename":"notes.md","content":"# hi"}"##;
    let (engine, _) = artifact_engine(vec![call("create_artifact", md), Reply::Text("Made it")], ws.path(), paths);
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let (_, updated) = artifact_turn(&mut c, "write notes");
    let folder = ws.path().join(byob_tools::artifact::ARTIFACT_DIR).join(&updated[0].id);
    let meta: serde_json::Value = serde_json::from_slice(&std::fs::read(folder.join("artifact.json")).unwrap()).unwrap();
    let chat = meta["chat"].as_str().unwrap().to_owned();
    c.send(ClientMsg::DeleteChat { id: chat.clone() });
    while !matches!(recv(&mut c), ServerMsg::ChatDeleted { .. }) {}
    assert!(folder.exists(), "deleting the chat deleted what it made");
    let library = |c: &mut crate::LocalConnection| loop {
        if let ServerMsg::Library { items } = recv(c) {
            break items;
        }
    };
    c.send(ClientMsg::ListLibrary);
    let items = library(&mut c);
    assert_eq!(items.len(), 1);
    assert!(items[0].chat_gone && items[0].chat == chat);
    c.send(ClientMsg::GetLibraryFile { chat: chat.clone(), id: updated[0].id.clone(), version: 1 });
    let (data, error) = loop {
        if let ServerMsg::LibraryFile { data, error, .. } = recv(&mut c) {
            break (data, error);
        }
    };
    assert!(error.is_none(), "{error:?}");
    assert_eq!(byob_protocol::media::decode(&data.unwrap()).unwrap(), b"# hi");
    // Deleting it yourself removes it for good.
    c.send(ClientMsg::DeleteArtifact { chat, id: updated[0].id.clone() });
    assert!(library(&mut c).is_empty());
    assert!(!folder.exists());
}

/// "Keep in Library" on a file of the chat in view: it's in the Library as a live file,
/// following the file; the file itself is untouched.
#[test]
fn a_kept_file_is_in_the_library_as_a_live_file() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let md = r##"{"title":"Notes","filename":"notes.md","content":"# hi"}"##;
    let (engine, _) = artifact_engine(vec![call("create_artifact", md), Reply::Text("Made it")], ws.path(), paths);
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    artifact_turn(&mut c, "write notes");
    std::fs::write(ws.path().join("plan.md"), "# my plan").unwrap();
    c.send(ClientMsg::AddLiveFile { path: "plan.md".into() });
    let note = loop {
        if let ServerMsg::Notice { level: byob_protocol::NoticeLevel::Info, text } = recv(&mut c) {
            break text;
        }
    };
    assert!(note.contains("plan.md"), "{note}");
    c.send(ClientMsg::ListLibrary);
    let items = loop {
        if let ServerMsg::Library { items } = recv(&mut c) {
            break items;
        }
    };
    let kept = items.iter().find(|i| i.live.as_deref() == Some("plan.md")).expect("the kept file is listed");
    assert_eq!(kept.artifact.title, "plan.md");
    assert_eq!(std::fs::read_to_string(ws.path().join("plan.md")).unwrap(), "# my plan");
}

#[test]
fn the_library_lists_every_chats_artifacts() {
    let dir = tempfile::tempdir().unwrap();
    let ws = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(dir.path());
    let md = r##"{"title":"Notes","filename":"notes.md","content":"# hi"}"##;
    let (engine, _) = artifact_engine(vec![call("create_artifact", md), Reply::Text("Made it")], ws.path(), paths);
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    let (_, updated) = artifact_turn(&mut c, "write notes");
    // From a new chat, the Library still has it, with the chat it came from.
    c.send(ClientMsg::NewChat { workspace: None });
    while !matches!(recv(&mut c), ServerMsg::Artifacts { .. }) {}
    c.send(ClientMsg::ListLibrary);
    let items = loop {
        if let ServerMsg::Library { items } = recv(&mut c) {
            break items;
        }
    };
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].artifact.id, updated[0].id);
    assert_eq!(items[0].artifact.title, "Notes");
    assert!(!items[0].chat.is_empty() && !items[0].chat_title.is_empty());
    // Its file is served from any chat (the Library's previews).
    c.send(ClientMsg::GetLibraryFile { chat: items[0].chat.clone(), id: items[0].artifact.id.clone(), version: 1 });
    let (data, error) = loop {
        if let ServerMsg::LibraryFile { data, error, .. } = recv(&mut c) {
            break (data, error);
        }
    };
    assert!(error.is_none(), "{error:?}");
    assert_eq!(byob_protocol::media::decode(&data.unwrap()).unwrap(), b"# hi");
    c.send(ClientMsg::GetLibraryFile { chat: "nope".into(), id: "x".into(), version: 1 });
    let error = loop {
        if let ServerMsg::LibraryFile { error, .. } = recv(&mut c) {
            break error;
        }
    };
    assert!(error.is_some());
}

/// A tool that shows the model an image (like `look_at_image`).
struct Eyes;

impl Tool for Eyes {
    fn spec(&self) -> ToolSpec {
        ToolSpec { name: "eyes".into(), description: "test".into(), parameters: json!({"type":"object"}) }
    }
    fn title(&self, _args: &Value) -> String {
        "Looked".into()
    }
    fn access(&self, _args: &Value) -> Access {
        Access::Read
    }
    fn run(&self, _args: &Value, ctx: &ToolContext<'_>) -> ToolOutput {
        assert!(ctx.show_image("data:image/png;base64,AAAA".into()));
        ToolOutput::ok("Image a.png.")
    }
}

/// An engine with the `eyes` tool; `vision`: the URL of a `vision` model role.
fn eyes_harness(script: Vec<Reply>, vision: Option<String>) -> Harness {
    let script = if script.is_empty() { vec![call("eyes", r#"{"question":"what color?"}"#), Reply::Text("It is red.")] } else { script };
    let (url, requests) = fake_llm(script, "final answer");
    let mut tools = Registry::default();
    tools.register(Arc::new(Eyes));
    let mut models = std::collections::BTreeMap::new();
    if let Some(v) = vision {
        models.insert(crate::turn::VISION_ROLE.to_owned(), InferenceConfig { base_url: v, ..Default::default() });
    }
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = PathBuf::from("/ws");
    config.tools = tools;
    config.models = models;
    config.auto_title = false;
    Harness { engine: EngineHandle::spawn_with(config).unwrap(), requests, runs: Arc::new(AtomicUsize::new(0)) }
}

#[test]
fn shown_images_follow_the_results_for_a_model_that_sees() {
    let h = eyes_harness(Vec::new(), None);
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "what color is a.png?", |_, _| panic!("reads must not ask"));
    assert_eq!(view.error, Some(None));
    assert_eq!(view.reply().content, "It is red.");
    let reqs = h.requests.lock().unwrap();
    let second = messages(&reqs[1]);
    let tool = &second[second.len() - 2];
    assert!(tool["content"].as_str().unwrap().starts_with("Image a.png.\n(The image is attached below."), "{tool}");
    let images = &second[second.len() - 1];
    assert_eq!(images["role"], "user");
    assert_eq!(images["content"][1]["image_url"]["url"], "data:image/png;base64,AAAA");
    // The first request carried no image.
    assert!(messages(&reqs[0]).iter().all(|m| m["content"].is_string()));
}

#[test]
fn a_vision_role_answers_for_the_model() {
    // The vision role's server: every request without tools gets "a red square".
    let (vision_url, vision_reqs) = fake_llm(vec![Reply::Text("unused")], "a red square");
    let h = eyes_harness(Vec::new(), Some(vision_url));
    let (mut c, _) = client(&h);
    let view = run_turn(&mut c, "what color is a.png?", |_, _| panic!("reads must not ask"));
    assert_eq!(view.error, Some(None));
    let reqs = h.requests.lock().unwrap();
    let results = tool_results(&reqs[1]);
    assert_eq!(results[0], "Image a.png.\nThe vision model looked at it for \"what color?\":\na red square");
    // The main model got no image; the vision model got the question and the image.
    assert!(messages(&reqs[1]).iter().all(|m| m["content"].is_string() || m["content"].is_null()));
    let asked = vision_reqs.lock().unwrap();
    let parts = &asked[0]["messages"][0]["content"];
    assert_eq!((parts[0]["text"].as_str(), parts[1]["image_url"]["url"].as_str()), (Some("what color?"), Some("data:image/png;base64,AAAA")));
}

/// The layout: a client gets it after the Welcome; the model's `ui_layout` reads it,
/// changes it (no approval card), and every client hears of it and it's in settings.json;
/// a client's `SetLayout` does the same, and a client without the cap hears nothing.
#[test]
fn the_model_changes_the_layout_and_every_window_follows() {
    use byob_protocol::layout::{Layout, Show};
    let home = tempfile::tempdir().unwrap();
    let paths = byob_store::Paths::at(home.path());
    paths.ensure().unwrap();
    let ask = Policy { read: Rule::Allow, write: Rule::Ask, network: Rule::Ask, execute: Rule::Ask, yolo: false, reviewed: false };
    let script = vec![
        call("ui_layout", "{}"),
        call("ui_layout", r#"{"show": {"reply.tokens": "hidden", "reply.speed": "hover"}, "order": {"reply": ["reply.time"]}}"#),
        call("ui_layout", r#"{"show": {"reply.color": "hidden"}}"#),
        Reply::Text("done"),
    ];
    let (url, requests) = fake_llm(script, "final answer");
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = home.path().join("ws");
    config.paths = Some(paths.clone());
    config.policy = Some(ask);
    config.auto_title = false;
    config.detect_local = false;
    // Plugins on (no bundled ones: the tool isn't named, so it's simply there).
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let layout_of = |c: &mut LocalConnection| loop {
        if let ServerMsg::Layout(l) = recv(c) {
            return l;
        }
    };
    let mut c = engine.connect(Arc::new(|| {}));
    c.send(ClientMsg::hello("test"));
    assert_eq!(layout_of(&mut c), Layout::default());
    while !matches!(recv(&mut c), ServerMsg::Transcript { .. }) {}
    let mut other = engine.connect(Arc::new(|| {}));
    other.send(ClientMsg::hello("other"));
    assert!(layout_of(&mut other).is_default());
    let mut old = engine.connect(Arc::new(|| {}));
    old.send(ClientMsg::Hello { protocol: byob_protocol::PROTOCOL_MAJOR, minor: 10, client: "old".into(), caps: vec![] });

    let view = run_turn(&mut c, "hide the token counts", |step, _| panic!("no approval for the layout: {step:?}"));
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert!(results[0].contains("- reply.tokens: shown") && results[0].contains("Region toolbar"), "{}", results[0]);
    assert!(results[1].starts_with("Changed") && results[1].contains("- reply.tokens: shown → hidden"), "{}", results[1]);
    assert!(results[2].contains("there's no \"reply.color\""), "{}", results[2]);
    let titles: Vec<&str> = view.reply().steps.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles[..2], ["Read the layout", "Layout: Hover for Speed, hid Tokens, reordered the reply"]);

    let now = layout_of(&mut other);
    assert_eq!((now.show("reply.tokens"), now.show("reply.speed")), (Show::Hidden, Show::Hover));
    assert_eq!(now.arrange("reply", &[]), ["reply.time", "reply.tokens", "reply.speed"]);
    assert_eq!(byob_store::Settings::load(&paths.settings()).value.layout, now, "kept");

    // A window's own change (Settings), to everyone.
    let mut mine = now.clone();
    mine.set_show("reply.tokens", Show::Shown);
    other.send(ClientMsg::SetLayout { layout: mine.clone() });
    assert_eq!(layout_of(&mut other), mine);
    assert_eq!(layout_of(&mut c), mine);
    assert_eq!(byob_store::Settings::load(&paths.settings()).value.layout, mine);
    // The client without the cap got none of it.
    let deadline = Instant::now() + Duration::from_millis(300);
    while Instant::now() < deadline {
        if let Some(m) = old.try_recv() {
            assert!(!matches!(m, ServerMsg::Layout(_)), "a client without the cap got the layout");
        }
    }
    drop(home);
}

/// `ui_look` reads the look of the window showing the chat and changes it there: the window
/// answers with its new look, and the model hears what changed and what wasn't applied.
#[test]
fn the_model_changes_the_windows_look() {
    use byob_protocol::look::{LookField, LookReport};
    let script = vec![
        call("ui_look", "{}"),
        call("ui_look", r#"{"set": {"accent": "orange", "corners": 99}}"#),
        call("ui_look", r#"{"set": {"sparkle": true}}"#),
        call("ui_look", r#"{"undo": true}"#),
        Reply::Text("done"),
    ];
    let (url, requests) = fake_llm(script, "final answer");
    let home = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = home.path().join("ws");
    config.auto_title = false;
    config.detect_local = false;
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let report = |accent: &str, corners: u32| LookReport {
        fields: vec![
            LookField { key: "accent".into(), value: serde_json::json!(accent), describe: "theme, blue, orange or #rrggbb".into() },
            LookField { key: "corners".into(), value: serde_json::json!(corners), describe: "0 to 16".into() },
        ],
        ..Default::default()
    };
    c.send(ClientMsg::ReportLook(report("theme", 8)));
    c.send(ClientMsg::SendMessage { text: "make it orange and rounder".into(), attachments: vec![] });
    let mut asked = Vec::new();
    loop {
        match recv(&mut c) {
            ServerMsg::SetLook { request, changes } => {
                asked.push(changes.clone());
                // The window applies what it can.
                let accent = changes.get("accent").and_then(|v| v.as_str()).unwrap_or("theme").to_owned();
                let mut r = report(&accent, 8);
                r.answered = Some(request);
                r.problems = vec!["corners: 99 is out of range (0 to 16)".into()];
                c.send(ClientMsg::ReportLook(r));
            }
            ServerMsg::EntryFinished { .. } => break,
            _ => {}
        }
    }
    assert_eq!(asked.len(), 2, "an unknown setting never reaches the window");
    assert_eq!(asked[1].get("undo"), Some(&serde_json::json!(true)), "undo is the window's to do");
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert!(results[0].contains("- accent: \"theme\" — theme, blue"), "{}", results[0]);
    assert!(results[1].contains("- accent: \"theme\" → \"orange\"") && results[1].contains("corners: 99 is out of range"), "{}", results[1]);
    assert!(results[2].contains("no setting \"sparkle\"") && results[2].contains("the settings are: accent, corners"), "{}", results[2]);
    assert!(results[3].contains("- accent: \"orange\" → \"theme\""), "undo says what moved: {}", results[3]);
}

/// `ui_screenshot`: the window showing the chat sends a screenshot, which reaches the model as
/// an image after the tool's result; a window that can't send one says why.
#[test]
fn the_model_sees_a_screenshot_of_the_window() {
    let script = vec![call("ui_screenshot", "{}"), call("ui_screenshot", "{}"), Reply::Text("done")];
    let (url, requests) = fake_llm(script, "final answer");
    let home = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = home.path().join("ws");
    config.auto_title = false;
    config.detect_local = false;
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let mut png = Vec::new();
    image::RgbImage::from_pixel(40, 30, image::Rgb([200, 30, 40])).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
    c.send(ClientMsg::SendMessage { text: "how does it look?".into(), attachments: vec![] });
    let mut asked = 0;
    loop {
        match recv(&mut c) {
            ServerMsg::Capture { request } => {
                asked += 1;
                let (image, error) = if asked == 1 { (Some(byob_protocol::media::encode(&png)), None) } else { (None, Some("no GPU".to_owned())) };
                c.send(ClientMsg::Captured { request, image, error });
            }
            ServerMsg::EntryFinished { .. } => break,
            _ => {}
        }
    }
    assert_eq!(asked, 2);
    let reqs = requests.lock().unwrap();
    let results = tool_results(reqs.last().unwrap());
    assert!(results[0].contains("A screenshot of the byob window showing this chat (40×30 px)"), "{}", results[0]);
    assert!(results[1].contains("couldn't take a screenshot: no GPU"), "{}", results[1]);
    let sent = reqs.last().unwrap().to_string();
    assert!(sent.contains("data:image/png;base64,"), "the image reached the model");
}

/// Regression: a window that wasn't drawing (hidden) didn't answer `ui_look` changes; the
/// tool said they failed, the model sent them again (and an undo), and they all applied
/// later. Now the tool says the change is waiting, reads say how many are, and further
/// changes aren't sent until the window has applied them.
#[test]
fn look_changes_the_window_hasnt_applied_are_waited_for() {
    use byob_protocol::look::{LookField, LookReport};
    let script = vec![
        call("ui_look", r#"{"set": {"accent": "orange"}}"#),
        call("ui_look", "{}"),
        call("ui_look", r#"{"undo": true}"#),
        Reply::Text("it's waiting"),
        call("ui_look", "{}"),
        Reply::Text("done"),
    ];
    let (url, requests) = fake_llm(script, "final answer");
    let home = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = home.path().join("ws");
    config.auto_title = false;
    config.detect_local = false;
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let report = |accent: &str| LookReport {
        fields: vec![LookField { key: "accent".into(), value: serde_json::json!(accent), describe: "theme, blue, orange or #rrggbb".into() }],
        ..Default::default()
    };
    c.send(ClientMsg::ReportLook(report("theme")));
    // The window is hidden: it holds the change.
    let turn = |c: &mut LocalConnection, text: &str| {
        c.send(ClientMsg::SendMessage { text: text.into(), attachments: vec![] });
        let mut held = Vec::new();
        loop {
            match recv(c) {
                ServerMsg::SetLook { request, .. } => held.push(request),
                ServerMsg::EntryFinished { .. } => return held,
                _ => {}
            }
        }
    };
    let held = turn(&mut c, "make it orange, no, undo");
    assert_eq!(held.len(), 1, "the undo wasn't sent while the change waited");
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert!(results[0].contains("will apply when the window draws again") && results[0].contains("Don't send it again"), "{}", results[0]);
    assert!(results[1].starts_with("1 look change(s) sent earlier haven't been applied yet"), "{}", results[1]);
    assert!(results[2].contains("1 earlier look change(s) haven't been applied yet") && results[2].contains("it wasn't sent"), "{}", results[2]);
    // The window comes back and applies what it held.
    let mut r = report("orange");
    r.answered = Some(held[0]);
    c.send(ClientMsg::ReportLook(r));
    assert!(turn(&mut c, "and now?").is_empty());
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    let last = results.last().unwrap();
    assert!(!last.contains("haven't been applied") && last.contains("- accent: \"orange\""), "applied late, nothing waits: {last}");
}

/// "Undo that": the layout before the model's last change comes back; with nothing left to
/// undo, it says so.
#[test]
fn the_model_undoes_its_layout_change() {
    use byob_protocol::layout::Layout;
    let script = vec![
        call("ui_layout", r#"{"show": {"reply.tokens": "hidden"}}"#),
        call("ui_layout", r#"{"undo": true}"#),
        call("ui_layout", r#"{"undo": true}"#),
        Reply::Text("done"),
    ];
    let (url, requests) = fake_llm(script, "final answer");
    let home = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = home.path().join("ws");
    config.policy = Some(Policy { read: Rule::Allow, write: Rule::Ask, network: Rule::Ask, execute: Rule::Ask, yolo: false, reviewed: false });
    config.auto_title = false;
    config.detect_local = false;
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    let view = run_turn(&mut c, "hide the tokens, no, undo that", |s, _| panic!("{s:?}"));
    assert_eq!(view.error, Some(None));
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert!(results[0].contains("reply.tokens: shown → hidden"), "{}", results[0]);
    assert!(results[1].contains("reply.tokens: hidden → shown"), "{}", results[1]);
    assert!(results[2].contains("no earlier layout"), "{}", results[2]);
    assert_eq!(view.reply().steps[1].title, "Layout: undid the last change");
    let _ = Layout::default();
}

/// Going back: the first message, edited, is sent again; what came after it is gone from
/// the chat and from what the model sees.
#[test]
fn going_back_to_a_message_starts_over_from_there() {
    let h = harness(vec![Reply::Text("one"), Reply::Text("two"), Reply::Text("three")], "echo", Access::Read);
    let (mut c, _) = client(&h);
    let earlier = run_turn(&mut c, "first", |_, _| {});
    run_turn(&mut c, "second", |_, _| {});
    let (first, reply) = (earlier.entries[0].id, earlier.entries[1].id);
    // Not a user message, or not here: refused, nothing changes.
    c.send(ClientMsg::Rewind { entry: reply, text: "x".into() });
    loop {
        if let ServerMsg::Notice { text, .. } = recv(&mut c) {
            assert!(text.contains("isn't in this chat"), "{text}");
            break;
        }
    }
    c.send(ClientMsg::Rewind { entry: first, text: "first, edited".into() });
    let mut view = View::default();
    while view.error.is_none() {
        view.apply(recv(&mut c));
    }
    let texts: Vec<&str> = view.entries.iter().map(|e| e.content.as_str()).collect();
    assert_eq!(texts, ["first, edited", "three"]);
    let reqs = h.requests.lock().unwrap();
    let sent: Vec<String> =
        messages(reqs.last().unwrap()).iter().filter(|m| m["role"] != "system").map(|m| m["content"].as_str().unwrap_or("").to_owned()).collect();
    assert_eq!(sent, ["first, edited"], "the model sees only the new start");
}

/// Without a window that reports its look, `ui_look` says so.
#[test]
fn ui_look_needs_a_window() {
    let (url, requests) = fake_llm(vec![call("ui_look", "{}"), Reply::Text("ok")], "final answer");
    let mut config = EngineConfig::new(InferenceConfig { base_url: url, ..Default::default() });
    config.workspace = PathBuf::from("/ws");
    config.auto_title = false;
    config.detect_local = false;
    config.plugins = Some(crate::extensions::PluginsConfig::default());
    let engine = EngineHandle::spawn_with(config).unwrap();
    let mut c = hello(&engine);
    run_turn(&mut c, "go dark", |s, _| panic!("{s:?}"));
    let results = tool_results(requests.lock().unwrap().last().unwrap());
    assert!(results[0].contains("no byob window is showing this chat"), "{}", results[0]);
}
