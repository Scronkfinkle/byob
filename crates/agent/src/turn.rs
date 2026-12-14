//! One assistant turn on a worker thread: stream a reply; while the model asks for tools,
//! run them (through the engine's permission gate) and call the model again with the
//! results. Everything visible is reported back into the engine inbox as [`TurnEvent`]s.

use std::any::Any;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use byob_llm::{ChatMessage, LlmError, StreamEvent, ToolCall, ToolCallFilter, Usage, toolprompt};
use byob_protocol::{Ask, Choice, FileChange, Review, ReviewDecision, Step, StepStatus, ToolAccess, TurnStats, View};
use byob_tools::{Access, Answer, Asker, Journal, Question, Registry, Tool, ToolContext, ToolOutput, UndoOp, UserQuestion, UserReply};
use serde_json::Value;

use crate::hooks::{self, Decision, Flow, Hooks, PromptInputs};
use crate::slot_leases::SlotLease;
use crate::{Input, adapt};

use crate::limits::{DETAIL_CHARS, EXTRA_ROUNDS, MAX_OUTPUT, MAX_REPEATS, REPEAT_QUOTE, cap, one_line, prefix};

pub const DEFAULT_SYSTEM_PROMPT: &str = "You are byob, a helpful assistant running inside a desktop harness. Be concise and accurate. \
Use the provided tools when they help; when a tool fails, read the error, fix the call and carry on; when the user declines a call, don't repeat it: explain instead.";

/// The error of a reply the user stopped (in [`TurnEvent::Finished`] and the saved entry).
pub const STOPPED: &str = "stopped";
/// The model role (settings `models`) that looks at images for models that can't see.
pub const VISION_ROLE: &str = "vision";
/// What the vision model is asked when the call has no `question`.
const VISION_QUESTION: &str =
    "Describe this image in detail. Copy out any text in it exactly, in reading order; write tables as Markdown tables and give the values of charts.";
/// Most images one call may show.
const MAX_TOOL_IMAGES: usize = 4;
/// Longest answer kept from the vision model (bytes).
const MAX_VISION_ANSWER: usize = 8 * 1024;

/// Ask the vision model role `question` about `images`; its answer, capped.
fn ask_vision(vision: &byob_llm::Client, question: &str, images: Vec<String>, cancel: &AtomicBool) -> Result<String, String> {
    let messages = [ChatMessage::user_with_images(question, images)];
    let out = vision.stream_chat(&messages, &[], cancel, |_| {}).map_err(|e| e.to_string())?;
    if out.cancelled {
        return Err("stopped".into());
    }
    let answer = out.content.trim();
    if answer.is_empty() {
        return Err("it gave no answer".into());
    }
    Ok(cap(answer.to_owned(), MAX_VISION_ANSWER, "the vision model's answer was cut"))
}

/// Sent when a turn ends with nothing for the user to read.
/// Said to the model (not shown in the chat) when a reply to a seitan room's messages ends
/// without posting there: small models narrate "I asked him…" without calling the tool.
const ROOM_NUDGE: &str = "(byob: you didn't call room_post, so the room saw nothing; only your user sees what you write here. If you meant to answer the room, call room_post now. If not, end now without writing anything more.)";
/// Shown after such a reply that still posted nothing.
const NOT_POSTED: &str = "_(Nothing was posted to the room.)_";
const NO_ANSWER_NUDGE: &str = "(byob: your last reply had no text, so the user saw nothing. Finish what you were doing if anything is left, then tell them in a sentence or two what you did.)";

/// Shown at the end of a reply the server cut off at the model's output limit.
const CUT_OFF: &str =
    "(The reply was cut off: the model reached its output limit before it finished. Ask it to go on, or raise Max tokens in the model's settings.)";

/// Shown at the end of a reply the server's content filter stopped (OpenAI, Azure:
/// `finish_reason: content_filter`).
const FILTERED: &str = "(The server's content filter stopped this reply.)";

/// Images shown to the model at most: earlier attachments (the latest ones), and, apart
/// from them, images from tool calls in a turn (see [`crate::attachments::hidden_images`]).
pub(crate) const MAX_LIVE_IMAGES: usize = 8;
/// How often a turn blocked on an approval re-checks its cancel flag.
const APPROVAL_POLL: Duration = Duration::from_millis(50);

/// The engine's answer to a [`TurnEvent::Gate`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Allowed without asking (policy or grant).
    Allow,
    /// Not run; the reason is shown on the step.
    Deny(String),
    /// A person answered the approval card: allowed or not.
    Answered(bool),
    /// A person answered a question card (`Ask::choice`) with this text.
    Replied(String),
    /// Reviewed approvals: ask this reviewer first, then gate again with its verdict on
    /// the step ([`Step::review`]). Only sent for a gate that said it can be reviewed.
    Review(Box<crate::review::Reviewer>),
}

impl Verdict {
    /// Why it may not run, if it may not.
    pub fn denied(&self) -> Option<String> {
        match self {
            Self::Allow | Self::Answered(true) | Self::Replied(_) => None,
            Self::Deny(reason) => Some(reason.clone()),
            Self::Answered(false) => Some(USER_SAID_NO.into()),
            // Not decided yet: nothing runs on it.
            Self::Review(_) => Some("it wasn't reviewed".into()),
        }
    }
}

pub(crate) const USER_SAID_NO: &str = "the user said no";

pub enum TurnEvent {
    Delta {
        id: u64,
        content: String,
        reasoning: String,
    },
    /// Add or replace a step of entry `id`.
    Step {
        id: u64,
        step: Step,
    },
    /// Ask the engine whether `step` may run. The engine answers on `reply`, at once or
    /// after a client answers the approval card. Dropping `reply` means deny. `reviewable`:
    /// the turn can have the call reviewed ([`Verdict::Review`]); questions a tool asks
    /// while running can't.
    Gate {
        id: u64,
        step: Step,
        reply: Sender<Verdict>,
        reviewable: bool,
    },
    /// A helper model request of entry `id` finished (the reviewer's): its tokens count
    /// toward the chat's use; the context is unchanged.
    Spent {
        id: u64,
        prompt: u64,
        completion: u64,
    },
    Finished {
        id: u64,
        error: Option<String>,
        stats: Option<TurnStats>,
    },
    /// Undo information for one call's file changes in entry `id`. `complete` is false if
    /// some change can't be undone (a tool that keeps no journal modified or deleted files).
    Undo {
        id: u64,
        ops: Vec<UndoOp>,
        complete: bool,
    },
    /// A model request of entry `id` finished (a compaction's summary request included).
    /// `context` is what the chat's context holds now; `estimated` if that is our estimate.
    Usage {
        id: u64,
        prompt: u64,
        completion: u64,
        context: u64,
        estimated: bool,
        engine: Option<byob_protocol::EngineMetrics>,
    },
    /// A compaction started (`true`) or ended in entry `id`'s turn.
    Compacting {
        id: u64,
        on: bool,
    },
    /// Entry `id`'s turn compacted the context; the engine stores it.
    Compacted {
        id: u64,
        made: Compacted,
    },
    /// Something the user should know that is not an error of the turn.
    Notice {
        id: u64,
        text: String,
    },
    /// Take back what entry `id` streamed after the first `content` bytes of its text and
    /// `reasoning` bytes of its reasoning (a request that broke off is tried again).
    Retract {
        id: u64,
        content: usize,
        reasoning: usize,
    },
    /// The user steered (the turn's steer flag is set) and entry `id`'s round is done: the
    /// engine moves the steering messages into the transcript after entry `id` and answers
    /// with them and the entry the reply goes on in, or `None` (nothing waits any more).
    /// Dropping `reply` means `None`.
    Steer {
        id: u64,
        reply: Sender<Option<Steered>>,
    },
}

/// What a turn gets when the user steered it (see [`TurnEvent::Steer`]).
#[derive(Debug, Clone)]
pub struct Steered {
    /// The assistant entry the reply goes on in.
    pub entry: u64,
    /// The user's message(s), as the model reads them.
    pub message: ChatMessage,
    /// It's what a seitan room said, not the user: it authorizes nothing.
    pub from_room: bool,
}

/// A compaction a turn made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compacted {
    /// Last entry the summary covers (0: none of the stored ones).
    pub through: u64,
    pub summary: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
}

/// Automatic compaction settings of one turn.
#[derive(Debug, Clone)]
pub struct AutoCompact {
    /// Compact when a request is estimated above this many tokens.
    pub at: usize,
    pub keep_turns: usize,
    /// The `utility` model role, if set: it writes the summaries (the turn's own model
    /// again if it fails).
    pub utility: Option<crate::compact::Helper>,
}

/// Everything a turn thread needs.
pub struct Setup {
    pub llm: byob_llm::Client,
    pub history: Vec<ChatMessage>,
    /// The assistant entry this turn writes into.
    pub entry: u64,
    pub cancel: Arc<AtomicBool>,
    pub inbox: Sender<Input>,
    /// The tools offered; the engine may swap them while the turn runs (a plugin changed),
    /// and each round takes the set current when it starts.
    pub tools: Arc<ToolSet>,
    /// Before the first request, ask the user whether the workspace's plugins (which came
    /// with its folder) may run their code.
    pub trust_ask: Option<TrustAsk>,
    pub workspace: Arc<PathBuf>,
    /// The chat the turn runs in (artifacts belong to it).
    pub chat: String,
    pub step_ids: Arc<AtomicU64>,
    /// Tool-calling mode, history budget and vision for this endpoint.
    pub plan: adapt::Plan,
    /// The entry each `history` message came from (0: none), see [`compact::history`].
    pub ids: Vec<u64>,
    /// The chat's last entry before this turn (0: none); a compaction in the middle of the
    /// tool loop covers up to it.
    pub prior: u64,
    /// Compact automatically (`None`: never).
    pub compact: Option<AutoCompact>,
    /// This is the child turn of `delegate` step `child` (its events go to that step).
    pub child: Option<u64>,
    /// A child turn also stops when its parent's flag is set (checked between steps; a
    /// watchdog copies it into `cancel` for the model stream).
    pub parent_cancel: Option<Arc<AtomicBool>>,
    /// Most tool calls this turn may make.
    pub max_calls: usize,
    /// Where `run_command` and friends run, as the chat's settings decide.
    pub env: Arc<byob_tools::EnvPlan>,
    /// The chat's hooks (see [`crate::hooks`]).
    pub hooks: Hooks,
    /// What the `before_prompt` hooks build the system prompt from, before the first
    /// request (`None`: keep `history`'s, as child turns do).
    pub prompt: Option<PromptInputs>,
    /// The `vision` model role, if set: it answers questions about images tools show
    /// ([`ToolContext::show_image`]) when the turn's own model can't see.
    pub vision: Option<byob_llm::Client>,
    /// The server slot this turn's requests run in (`None`: the server picks). Held until
    /// the turn ends; see [`crate::slot_leases`].
    pub slot: Option<SlotLease>,
    /// Run this call instead of asking the model (a builtin command such as `/bench`): its
    /// result is the reply, and no model request is made.
    pub scripted: Option<ToolCall>,
    /// Set by the engine when the user sent a message for this turn ([`TurnEvent::Steer`]);
    /// checked after every round of tool calls. `None`: it can't be steered (a subagent).
    pub steer: Option<Arc<AtomicBool>>,
    /// A child turn's reviewer is shown the user's request from here (its own history is
    /// only the task the assistant wrote). `None`: a top-level turn.
    pub review_parent: Option<crate::review::Parent>,
    /// A child turn shares its parent's ledger of calls the reviewer denied. `None`: a new
    /// one.
    pub review_denied: Option<crate::review::Denied>,
    /// Asynchronous `wv-serve` `p-SAM` seed/reset worker (`None` for child subagents).
    pub(crate) sam: Option<crate::sam_worker::SamHandle>,
}

/// A turn's tools, swappable between rounds (never during a call: a round works on the
/// [`ToolSet::snapshot`] it took when it started).
#[derive(Default)]
pub struct ToolSet(Mutex<Registry>);

impl ToolSet {
    pub fn new(tools: Registry) -> Arc<Self> {
        Arc::new(Self(Mutex::new(tools)))
    }

    /// The tools as they are now (cheap: the registry holds `Arc`s).
    pub fn snapshot(&self) -> Registry {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Offer `tools` from the next round on.
    pub fn swap(&self, tools: Registry) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = tools;
    }
}

/// The question about a workspace's plugins that came with its folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustAsk {
    pub plugins: Vec<String>,
    /// What saying yes turns on (for the card).
    pub text: String,
}

/// Send a turn's event to the engine, as a child's event if `child` is set.
pub(crate) fn emit_to(inbox: &Sender<Input>, child: Option<u64>, event: TurnEvent) {
    let _ = inbox.send(match child {
        Some(step) => Input::Child { step, event },
        None => Input::Turn(event),
    });
}

/// How a child turn ended, for its report.
pub(crate) struct ChildOutcome {
    /// `None`: it answered. Otherwise why not, and whether it was stopped (rather than failed).
    pub failure: Option<(String, bool)>,
    /// Its final answer (the last round's text); empty if it never got there.
    pub answer: String,
    /// Everything it streamed.
    pub content: String,
    /// Tools it ran, by name, with counts.
    pub ran: BTreeMap<String, usize>,
    pub calls: usize,
    pub usage: Usage,
}

/// Run a child turn on this thread (a `delegate` step's subagent).
pub(crate) fn run_child(setup: Setup) -> ChildOutcome {
    let mut turn = Turn::new(setup);
    let result = catch_unwind(AssertUnwindSafe(|| turn.run()));
    let failure = match result {
        Ok(Ok(())) => None,
        Ok(Err(End::Stopped)) => Some(("stopped".to_owned(), true)),
        Ok(Err(End::Error(e))) => Some((e, false)),
        Err(_) => Some(("internal error: the subagent crashed".to_owned(), false)),
    };
    ChildOutcome {
        failure,
        answer: std::mem::take(&mut turn.answer),
        content: std::mem::take(&mut turn.content),
        ran: std::mem::take(&mut turn.ran),
        calls: turn.calls,
        usage: turn.usage,
    }
}

/// A failed turn's error as saved. One that reads as a stop's marker ([`STOPPED`], a
/// routine's time limit), say from a plugin's hook, is marked a failure: only byob's own
/// stops may read as stops (the model is told the user stopped those, see
/// `compact::history`).
fn failure_text(e: String) -> String {
    if e == STOPPED || e == crate::routines::RAN_TOO_LONG { format!("failed: {e}") } else { e }
}

pub fn spawn(setup: Setup) -> std::io::Result<()> {
    thread::Builder::new().name("byob-turn".into()).spawn(move || {
        let started = Instant::now();
        let inbox = setup.inbox.clone();
        let mut turn = Turn::new(setup);
        let result = catch_unwind(AssertUnwindSafe(|| turn.run()));
        // The entry it ended in (steering moves a reply on to a new one).
        let id = turn.s.entry;
        // Free the slot before the chat can start its next turn (which wants it back).
        drop(turn.s.slot.take());
        let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let stats = TurnStats {
            prompt_tokens: turn.usage.prompt_tokens,
            completion_tokens: turn.usage.completion_tokens,
            elapsed_ms,
            model_calls: turn.model_calls,
            context_tokens: turn.context_tokens,
        };
        let stopped = matches!(result, Ok(Err(End::Stopped)));
        let (error, stats) = match result {
            Ok(Ok(())) => (None, Some(stats)),
            Ok(Err(End::Stopped)) => (Some(STOPPED.to_owned()), Some(stats)),
            Ok(Err(End::Error(e))) => (Some(failure_text(e)), turn.rounds_done.then_some(stats)),
            Err(_) => (Some("internal error: the turn crashed".to_owned()), None),
        };
        // The turn is over for the user before its observers run (they may take their
        // time); they get the turn's stop flag.
        let _ = inbox.send(Input::Turn(TurnEvent::Finished { id, error: error.clone(), stats }));
        let end = hooks::TurnEndCtx {
            entry: id,
            chat: &turn.s.chat,
            workspace: turn.s.workspace.as_path(),
            answer: &turn.answer,
            error: error.as_deref().filter(|_| !stopped),
            stopped,
        };
        turn.s.hooks.on_turn_end(&end, &turn.s.cancel);
    })?;
    Ok(())
}

enum End {
    Stopped,
    Error(String),
}

struct Turn {
    s: Setup,
    /// This round's tools (taken from `s.tools` when the round starts).
    tools: Registry,
    /// Names of the tools this round's request offered (after the `before_request` hooks).
    offered: Vec<String>,
    messages: Vec<ChatMessage>,
    usage: Usage,
    /// At least one model request completed (so `usage` means something).
    rounds_done: bool,
    /// Bytes of visible content streamed so far (for step offsets).
    content_len: usize,
    /// Newlines the visible content ends with.
    tail_newlines: usize,
    /// Some reasoning was streamed this turn (a later round's starts a new paragraph).
    reasoned: bool,
    /// Bytes of reasoning streamed so far.
    reasoning_len: usize,
    /// Tool calls attempted this turn (including refused ones).
    calls: usize,
    /// Bytes of tool output given to the model this turn.
    output_used: usize,
    /// `name:args` → result text, for repeated-call detection.
    seen: BTreeMap<String, String>,
    repeats: usize,
    /// The model was asked once to answer after it ended with nothing to show.
    nudged: bool,
    /// A seitan room's messages are waiting for this reply (it started with them, or they
    /// were steered in): how many times the room tools that answer a room had run then.
    room_answer: Option<usize>,
    /// The model was told once that it hadn't posted, and what it wrote before that.
    room_nudged: Option<String>,
    /// The request was fitted into a smaller context after the server said it was too long.
    shrunk: bool,
    /// Undo journal for the file changes of this turn.
    journal: Journal,
    /// This turn, for tools ([`ToolContext::turn`]): `<entry>-<started>[-a<child>]`.
    turn_id: Arc<str>,
    /// Model requests made (compactions included).
    model_calls: u64,
    /// How full the context was after the latest request.
    context_tokens: u64,
    /// Native hooks' per-turn state, by hook id.
    hook_state: BTreeMap<String, Box<dyn Any + Send>>,
    /// The final answer (text of the round that made no tool calls).
    answer: String,
    /// All visible text streamed (kept for child turns' reports).
    content: String,
    /// Tools that ran, with counts.
    ran: BTreeMap<String, usize>,
    /// Images tools showed this round, for the model after the round's results.
    round_images: Vec<String>,
    /// Images tools showed this turn, still in the messages (see [`crate::attachments::ToolImages`]).
    tool_images: crate::attachments::ToolImages,
    /// What the user wrote in the chat, oldest first (for the reviewer: only these
    /// authorize).
    said: Vec<String>,
    /// This turn's calls so far, without results (for the reviewer).
    called: Vec<crate::review::Called>,
    /// Calls the reviewer denied since the user's latest message, and why, by `name:args`:
    /// not put to it again. A child turn shares its parent's.
    review_denied: crate::review::Denied,
    /// True after async `sam.seed(...)` calls were enqueued this round and need a brief
    /// barrier before the next model request so `p-SAM` sees the newly read/edited files.
    sam_pending: bool,
    /// Last `wv-serve /health` counter snapshot in this turn, for live per-round deltas.
    last_wv_health: Option<byob_llm::WvHealthCounters>,
}

/// A call that passed the checks and the gate, about to run.
struct Opened {
    tool: Arc<dyn Tool>,
    name: String,
    args: Value,
    /// For repeated-call detection.
    key: String,
    step: Step,
}

/// A concurrent call running on its own thread.
struct Started {
    opened: Opened,
    done: Receiver<(ToolOutput, Vec<UndoOp>, bool, Vec<View>, Vec<String>)>,
}

/// What a running tool can reach of its turn ([`ToolContext::host`]): enough to start a
/// child turn whose events land on the call's step (see `delegate`).
pub(crate) struct TurnHost {
    pub entry: u64,
    /// The call's step.
    pub step_id: u64,
    /// The step's offset in the reply.
    pub at: usize,
    pub inbox: Sender<Input>,
    /// The turn's stop flag.
    pub cancel: Arc<AtomicBool>,
    pub workspace: Arc<PathBuf>,
    pub chat: String,
    pub step_ids: Arc<AtomicU64>,
    pub env: Arc<byob_tools::EnvPlan>,
    /// The round's tools.
    pub tools: Registry,
    /// The turn's hooks (a child turn runs the tool hooks too).
    pub hooks: Hooks,
    /// This is a child turn (children can't start children).
    pub child: bool,
    /// The tool reported the step itself (the turn doesn't finish it).
    pub owns_step: AtomicBool,
    /// The turn's vision model role (child turns use it too).
    pub vision: Option<byob_llm::Client>,
    /// What a child turn's reviewer is shown of this chat (empty in a child turn).
    pub review_parent: crate::review::Parent,
    /// The turn's ledger of calls the reviewer denied (a child turn shares it).
    pub review_denied: crate::review::Denied,
}

impl Turn {
    fn new(s: Setup) -> Self {
        let messages = s.history.clone();
        let room_answer = last_user_is_room(&messages).then_some(0);
        let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let tag = s.child.map(|c| format!("-a{c}")).unwrap_or_default();
        let turn_id = format!("{}-{started}{tag}", s.entry);
        let journal = Journal::new(s.workspace.as_path(), &turn_id);
        let tools = s.tools.snapshot();
        let said = crate::review::user_messages(&s.history);
        let review_denied = s.review_denied.clone();
        Self {
            s,
            tools,
            offered: Vec::new(),
            messages,
            usage: Usage::default(),
            rounds_done: false,
            content_len: 0,
            tail_newlines: 0,
            reasoned: false,
            reasoning_len: 0,
            calls: 0,
            output_used: 0,
            seen: BTreeMap::new(),
            repeats: 0,
            nudged: false,
            room_answer,
            room_nudged: None,
            shrunk: false,
            journal,
            turn_id: turn_id.into(),
            model_calls: 0,
            context_tokens: 0,
            hook_state: BTreeMap::new(),
            answer: String::new(),
            content: String::new(),
            ran: BTreeMap::new(),
            round_images: Vec::new(),
            said,
            called: Vec::new(),
            review_denied: review_denied.unwrap_or_default(),
            tool_images: Default::default(),
            sam_pending: false,
            last_wv_health: None,
        }
    }

    fn cancelled(&self) -> bool {
        self.s.cancel.load(Ordering::Relaxed) || self.s.parent_cancel.as_ref().is_some_and(|p| p.load(Ordering::Relaxed))
    }

    fn emit(&self, event: TurnEvent) {
        emit_to(&self.s.inbox, self.s.child, event);
    }

    fn tools_on(&self) -> bool {
        !self.tools.is_empty() && self.calls < self.s.max_calls && self.repeats < MAX_REPEATS
    }

    fn run(&mut self) -> Result<(), End> {
        if let Some(ask) = self.s.trust_ask.take() {
            self.ask_trust(&ask);
        }
        if let Some(call) = self.s.scripted.take() {
            return self.run_scripted(call);
        }
        // The system prompt: every before_prompt hook, in order (plugins' backends included).
        if let Some(inputs) = self.s.prompt.take() {
            let text = self.s.hooks.before_prompt(&inputs, &self.s.cancel).map_err(End::Error)?;
            if let Some(first) = self.messages.first_mut().filter(|m| m.role == "system") {
                *first = ChatMessage::system(text);
            }
        }
        let max_rounds = self.s.max_calls.saturating_add(EXTRA_ROUNDS);
        for round in 0..max_rounds {
            // Plugins may have changed since the last round (the model made a tool).
            self.tools = self.s.tools.snapshot();
            let tools_on = self.tools_on();
            let mut specs = if tools_on { specs(&self.tools) } else { Vec::new() };
            self.before_request(&mut specs, round)?;
            // A hook may have hidden tools: calls to those are refused like unknown ones.
            self.offered = specs.iter().map(|s| s.name.clone()).collect();
            let out = self.model_call(&specs)?;
            if out.cancelled {
                return Err(End::Stopped);
            }
            let cut_off = out.finish_reason.as_deref() == Some("length");
            let prompt = self.s.plan.prompt_tools;
            let (text, calls, unfinished) = if prompt && tools_on {
                let mut parsed = toolprompt::parse_tool_calls(&out.content, &specs);
                let unfinished = parsed.unfinished && out.tool_calls.is_empty();
                // Servers with a tool parser may turn call text into structured calls anyway.
                parsed.calls.extend(out.tool_calls);
                (parsed.text, parsed.calls, unfinished)
            } else if prompt && !self.tools.is_empty() {
                // Tools are off (the limit): a call it writes anyway is ignored, and its
                // markup isn't the answer.
                (toolprompt::parse_tool_calls(&out.content, &crate::turn::specs(&self.tools)).text, Vec::new(), false)
            } else {
                (out.content, out.tool_calls, false)
            };
            let calls = usable_calls(calls, self.s.entry);
            // Cut off at the output limit while writing its last call: that call's arguments
            // are incomplete (half a file, say), so it isn't run.
            let cut_call = cut_off && calls.last().is_some_and(|c| if prompt { unfinished } else { parse_arguments(&c.arguments).is_err() });
            // With tools off, calls the model makes anyway are ignored: its text is the answer.
            if calls.is_empty() || !tools_on {
                // It stopped without a word for the user (its thinking said what it meant to
                // do next, nothing else did): ask once for the reply, tools still on. Not when
                // the output limit cut it off: asking again would only hit the limit again.
                let filtered = out.finish_reason.as_deref() == Some("content_filter");
                if text.trim().is_empty() && self.content.trim().is_empty() && !self.nudged && !cut_off && !filtered && round + 1 < max_rounds {
                    self.nudged = true;
                    self.note_for_model(NO_ANSWER_NUDGE.to_owned());
                    continue;
                }
                // A reply to a room that never posted there: one reminder, then a note.
                let unposted = self.room_answer.is_some_and(|at| self.room_acts() <= at) && tools_on && self.tools.get(crate::room_tools::POST).is_some();
                if unposted && self.room_nudged.is_none() && !cut_off && !filtered && round + 1 < max_rounds {
                    if !text.trim().is_empty() {
                        self.messages.push(ChatMessage::assistant(text.clone()));
                    }
                    self.note_for_model(ROOM_NUDGE.to_owned());
                    self.room_nudged = Some(text);
                    continue;
                }
                // Told it hadn't posted and wrote nothing more: what it said before is the answer.
                let text = match self.room_nudged.take() {
                    Some(before) if text.trim().is_empty() => before,
                    Some(before) => format!("{before}\n\n{text}").trim().to_owned(),
                    None => text,
                };
                self.answer = text;
                if unposted && !cut_off && !filtered {
                    self.say_cut_off(NOT_POSTED);
                }
                if cut_off {
                    self.say_cut_off(CUT_OFF);
                } else if filtered {
                    self.say_cut_off(FILTERED);
                }
                return Ok(());
            }
            if prompt {
                self.messages.push(toolprompt::fallback_assistant_message(&text, &calls));
            } else {
                let text = Some(text).filter(|c| !c.trim().is_empty());
                // The reasoning goes back with the calls so the model keeps its train of thought
                // (Anthropic: the reply's own blocks, thinking included).
                self.messages.push(ChatMessage::assistant_tool_calls(text, &calls).with_native(out.native).with_reasoning(out.reasoning, out.reasoning_field));
            }
            let mut results = self.call_all(calls.get(..calls.len().saturating_sub(usize::from(cut_call))).unwrap_or_default());
            if let Some(call) = calls.last().filter(|_| cut_call) {
                results.push(self.refuse_cut_call(call));
            }
            for (call, result) in calls.iter().zip(results) {
                self.messages.push(if prompt { toolprompt::fallback_tool_result(call, &result) } else { ChatMessage::tool_result(call.id.clone(), result) });
            }
            self.show_round_images(prompt);
            if self.cancelled() {
                return Err(End::Stopped);
            }
            self.take_steering();
        }
        Err(End::Error(format!("stopped after {max_rounds} model requests without an answer")))
    }

    /// A scripted turn: run `call` as the model would have, then show its result as the
    /// reply. The history keeps the call and its result, so a later turn's model sees both.
    fn run_scripted(&mut self, call: ToolCall) -> Result<(), End> {
        self.tools = self.s.tools.snapshot();
        self.offered = vec![call.name.clone()];
        let calls = vec![call];
        self.messages.push(ChatMessage::assistant_tool_calls(None, &calls));
        let result = self.call_all(&calls).into_iter().next().unwrap_or_default();
        if self.cancelled() {
            return Err(End::Stopped);
        }
        let mut shown = Shown::new(self.content_len);
        shown.send(&self.s.inbox, self.s.child, self.s.entry, result.clone(), String::new());
        self.content_len = shown.len;
        self.content.push_str(&result);
        self.answer = result;
        Ok(())
    }

    /// The `before_request` hooks (compaction among them) may change the messages and
    /// the tools of this request, or end the turn.
    fn before_request(&mut self, specs: &mut Vec<byob_llm::ToolSpec>, round: usize) -> Result<(), End> {
        let inbox = self.s.inbox.clone();
        let child = self.s.child;
        let emit = move |e: TurnEvent| emit_to(&inbox, child, e);
        let mut ctx = hooks::RequestCtx {
            entry: self.s.entry,
            round,
            child: self.s.child.is_some(),
            chat: &self.s.chat,
            workspace: self.s.workspace.as_path(),
            messages: &mut self.messages,
            specs,
            llm: &self.s.llm,
            plan: &self.s.plan,
            cancel: &self.s.cancel,
            ids: &self.s.ids,
            prior: self.s.prior,
            compact: self.s.compact.as_ref(),
            usage: &mut self.usage,
            model_calls: &mut self.model_calls,
            state: &mut self.hook_state,
            emit: &emit,
        };
        match self.s.hooks.before_request(&mut ctx) {
            Flow::Continue => Ok(()),
            Flow::Stop(_) if self.cancelled() => Err(End::Stopped),
            Flow::Stop(reason) => Err(End::Error(reason)),
        }
    }

    /// Ask once whether the workspace's plugins that came with its folder may run their
    /// code; the engine records the answer and, on yes, adds their tools before the first
    /// request.
    fn ask_trust(&mut self, ask: &TrustAsk) {
        let asker = TurnAsker {
            inbox: self.s.inbox.clone(),
            child: self.s.child,
            entry: self.s.entry,
            step_ids: Arc::clone(&self.s.step_ids),
            cancel: Arc::clone(&self.s.cancel),
            tool: "plugins".into(),
            at: self.content_len,
            host: None,
        };
        let q = Question {
            title: format!("Turn on this workspace's plugins: {}", ask.plugins.join(", ")),
            text: ask.text.clone(),
            warning: Some("They came with the workspace folder and run their own code.".into()),
            access: Access::Execute,
            always_ask: false,
        };
        let trust = match asker.ask(&q) {
            Answer::Yes | Answer::AutoYes => true,
            Answer::No => false,
            // Nobody answered (stopped, or the policy refuses code): ask again next time.
            Answer::AutoNo => return,
        };
        let op = crate::plugins::PluginOp::Trust { plugins: ask.plugins.clone(), trust };
        let _ = crate::plugins::request(&self.s.inbox, &self.s.chat, op, &self.s.cancel);
    }

    /// One model request, through [`Self::model_call_once`]. A request the server failed (a 5xx, or an error in the stream: often the model wrote
    /// a tool call the server couldn't parse) is tried again, up to [`MODEL_RETRIES`] times;
    /// for a parse error the model is told what was wrong first.
    fn model_call(&mut self, specs: &[byob_llm::ToolSpec]) -> Result<byob_llm::ChatOutcome, End> {
        let mut tries = 0usize;
        loop {
            let mark = (self.content_len, self.tail_newlines, self.content.len(), self.reasoned, self.reasoning_len);
            match self.model_call_once(specs) {
                Err(e) if tries < MODEL_RETRIES && !self.cancelled() && retryable(&e) => {
                    // What the broken request streamed goes: the next try writes it again.
                    let (content_len, tail_newlines, streamed, reasoned, reasoning_len) = mark;
                    if (self.content_len, self.reasoning_len) != (content_len, reasoning_len) {
                        self.emit(TurnEvent::Retract { id: self.s.entry, content: content_len, reasoning: reasoning_len });
                    }
                    (self.content_len, self.tail_newlines, self.reasoned, self.reasoning_len) = (content_len, tail_newlines, reasoned, reasoning_len);
                    self.content.truncate(streamed);
                    let e = e.to_string();
                    tries = tries.saturating_add(1);
                    log::warn!("model request failed ({e}); trying again ({tries}/{MODEL_RETRIES})");
                    if unparsed_reply(&e) {
                        self.note_for_model(format!(
                            "[byob: the server couldn't read your last reply ({}). Write it again; give any tool call's arguments as one valid JSON object.]",
                            one_line(&e, 300)
                        ));
                    } else if !self.wait(RETRY_PAUSE.saturating_mul(u32::try_from(tries).unwrap_or(1))) {
                        return Err(End::Stopped);
                    }
                }
                Err(e) if tries > 0 => return Err(End::Error(format!("{e} (tried {} times)", tries.saturating_add(1)))),
                result => return result.map_err(|e| End::Error(e.to_string())),
            }
        }
    }

    /// Add `text` for the model: onto the last user message, or as a new one (some chat
    /// templates refuse two user messages in a row).
    /// Times this reply ran the tools that answer a room (post, or leave it).
    fn room_acts(&self) -> usize {
        [crate::room_tools::POST, crate::room_tools::LEAVE].iter().map(|t| self.ran.get(*t).copied().unwrap_or(0)).sum()
    }

    fn note_for_model(&mut self, text: String) {
        match self.messages.last_mut().filter(|m| m.role == "user") {
            Some(last) => last.content = Some(format!("{}\n\n{text}", last.content.take().unwrap_or_default())),
            None => self.messages.push(ChatMessage::user(text)),
        }
    }

    /// Between rounds: if the user sent messages for this turn, get them from the engine
    /// (which splits the reply around them in the transcript) and go on in the entry it
    /// gives, with them as the newest user message.
    fn take_steering(&mut self) {
        let Some(flag) = self.s.steer.as_ref().filter(|f| f.load(Ordering::Relaxed)) else { return };
        flag.store(false, Ordering::Relaxed);
        let (reply, answer) = channel();
        self.emit(TurnEvent::Steer { id: self.s.entry, reply });
        // The engine answers at once; a closed channel (the engine is gone) is no steering.
        let Ok(Some(steered)) = answer.recv() else { return };
        if steered.entry != self.s.entry {
            self.s.entry = steered.entry;
            // A new entry: its text, reasoning and step offsets start over.
            (self.content_len, self.tail_newlines, self.reasoned, self.reasoning_len) = (0, 0, false, 0);
            self.content.clear();
            self.nudged = false;
        }
        // After tool results that are user messages (prompt-based tools) or a round's images,
        // joined to that message: some chat templates refuse two user messages in a row.
        let mut message = steered.message;
        // A room's messages came in: this reply should answer the room (or say why not).
        if steered.from_room {
            self.room_answer = Some(self.room_acts());
        }
        // A new request from the user: the reviewer may be asked again. (A room's messages
        // aren't the user's: they authorize nothing.)
        if !steered.from_room {
            if let Some(text) = message.content.as_deref() {
                self.said.push(text.to_owned());
            }
            self.review_denied.lock().unwrap_or_else(PoisonError::into_inner).clear();
        }
        match self.messages.last_mut().filter(|m| m.role == "user") {
            Some(last) => {
                let text = message.content.take().unwrap_or_default();
                last.content = Some(format!("{}\n\n{text}", last.content.take().unwrap_or_default()));
                last.images.append(&mut message.images);
            }
            None => self.messages.push(message),
        }
    }

    /// Sleep `d` unless the turn is stopped; false if it was.
    fn wait(&self, d: Duration) -> bool {
        let until = Instant::now() + d;
        while Instant::now() < until {
            if self.cancelled() {
                return false;
            }
            thread::sleep(Duration::from_millis(50));
        }
        !self.cancelled()
    }

    /// One model request. If the server rejects native tools and the plan allows it, switch
    /// this turn (and, via the engine, the endpoint) to prompt-based tool calling and retry once.
    fn model_call_once(&mut self, specs: &[byob_llm::ToolSpec]) -> Result<byob_llm::ChatOutcome, LlmError> {
        match self.stream(specs) {
            Err(e) if !specs.is_empty() && !self.s.plan.prompt_tools && self.s.plan.fallback && adapt::rejects_tools(&e) => {
                log::warn!("server rejected native tools ({e}); retrying with prompt-based tool calling");
                self.s.plan.prompt_tools = true;
                self.s.plan.fallback = false;
                self.messages = toolprompt::to_fallback(&self.messages);
                let _ = self.s.inbox.send(Input::Adapt(adapt::Event::ToolsRejected { key: self.s.plan.key.clone() }));
                self.stream(specs)
            }
            // Too long for the model's real context window (smaller than byob thought, or the
            // estimate was off): once, fitted into two thirds of what was sent.
            Err(e) if !self.shrunk && adapt::overflows_context(&e) => {
                self.shrunk = true;
                let sent = self.s.plan.raw_tokens(&self.messages, specs);
                let context = self.s.plan.context.min(sent).saturating_mul(2) / 3;
                log::warn!("the request was too long for the model ({e}); fitting it into {context} tokens and trying again");
                self.s.plan.context = context.max(1024);
                self.s.plan.reserve = byob_llm::budget::default_reply_reserve(self.s.plan.context);
                let text = "The conversation was too long for the model's context window, so older messages were shortened. If this keeps happening, set the model's context window in its settings.".to_owned();
                self.emit(TurnEvent::Notice { id: self.s.entry, text });
                self.stream(specs)
            }
            // A model that can't take images, on a server that didn't say so: again without
            // them. A refusal that doesn't name images may be about them too (earlier
            // attachments go along on every turn): tried once without them as well. Either
            // way the endpoint remembers, unless its probe said it sees and the refusal
            // didn't name images.
            Err(e)
                if self.s.plan.vision != Some(false)
                    && self.messages.iter().any(|m| !m.images.is_empty())
                    && (adapt::rejects_images(&e) || adapt::may_be_the_images(&e)) =>
            {
                let named = adapt::rejects_images(&e);
                let probed = self.s.plan.vision == Some(true);
                log::warn!("the server refused a request with images ({e}); sending it without them");
                self.s.plan.vision = Some(false);
                let result = self.stream(specs);
                if named || (result.is_ok() && !probed) {
                    let _ = self.s.inbox.send(Input::Adapt(adapt::Event::ImagesRejected { key: self.s.plan.key.clone() }));
                    let text = "This model can't take images, so they were left out. A \"vision\" model role in settings can look at them for it.".to_owned();
                    self.emit(TurnEvent::Notice { id: self.s.entry, text });
                }
                // Not the images after all: the first refusal says what went wrong.
                if result.is_err() && !named {
                    return Err(e);
                }
                result
            }
            result => result,
        }
    }

    /// One model request; streams visible text to clients. In prompt mode, tool-call markup
    /// is hidden from the stream (the full text is still returned for parsing).
    fn stream(&mut self, specs: &[byob_llm::ToolSpec]) -> Result<byob_llm::ChatOutcome, LlmError> {
        let id = self.s.entry;
        let inbox = &self.s.inbox;
        let prompt = self.s.plan.prompt_tools;
        let request = self.s.plan.request(&self.messages, specs);
        let wire_specs = if prompt { &[][..] } else { specs };
        // Text of a later round starts a new paragraph.
        let mut shown = Shown::new(self.content_len);
        shown.tail_newlines = self.tail_newlines;
        shown.think_separate = self.reasoned;
        shown.reasoning_len = self.reasoning_len;
        // Call markup is hidden even with tools off (the model may write a call anyway).
        let mut filter = (prompt && !(specs.is_empty() && self.tools.is_empty())).then(ToolCallFilter::default);
        let child = self.s.child;
        let slot = self.s.slot.as_ref().map(SlotLease::id);
        let session = (self.s.plan.sam && self.s.child.is_none()).then_some(self.s.chat.as_str());
        if self.sam_pending {
            self.sam_pending = false;
            if let Some(sam) = &self.s.sam {
                sam.flush(Duration::from_millis(250));
            }
        }
        let greedy_tool_calls = if self.s.child.is_none() { self.s.plan.greedy_tool_calls } else { None };
        let hint = byob_llm::StreamHint { slot, session, greedy_tool_calls };
        let track_wv_health = self.s.child.is_none() && (self.s.plan.sam || self.s.plan.greedy_tool_calls.is_some());
        if track_wv_health && self.last_wv_health.is_none() {
            self.last_wv_health = self.s.llm.wv_health_counters();
        }
        let streamed = &mut self.content;
        // Set when the model runs on into results it made up: the reply ends there.
        let made_up = AtomicBool::new(false);
        let stop_when = byob_llm::StopWhen { cancel: &self.s.cancel, also: Some(&made_up), deadline: None };
        let result = self.s.llm.stream_chat_with_hint_until(&request, wire_specs, hint, stop_when, |ev| {
            let (content, reasoning) = match ev {
                StreamEvent::Content(t) => (t, String::new()),
                StreamEvent::Reasoning(t) => (String::new(), t),
            };
            let content = match filter.as_mut() {
                Some(f) => {
                    let shown = f.push(&content);
                    if f.made_up_at().is_some() {
                        made_up.store(true, Ordering::Relaxed);
                    }
                    shown
                }
                None => content,
            };
            streamed.push_str(&content);
            shown.send(inbox, child, id, content, reasoning);
        });
        if let Some(f) = filter.as_mut() {
            let rest = f.finish();
            streamed.push_str(&rest);
            shown.send(inbox, child, id, rest, String::new());
        }
        self.content_len = shown.len;
        self.tail_newlines = shown.tail_newlines;
        self.reasoned |= shown.reasoned;
        self.reasoning_len = shown.reasoning_len;
        let mut out = result?;
        // It wrote its calls, then results of its own and more on top: what it wrote up to
        // the made-up results is the reply (the calls run for real), the rest is dropped.
        if let Some(at) = filter.as_ref().and_then(ToolCallFilter::made_up_at) {
            log::warn!("the model went on past its tool calls with results it made up ({} bytes); stopped it there", out.content.len().saturating_sub(at));
            if out.content.is_char_boundary(at) {
                out.content.truncate(at);
            }
            out.cancelled = self.cancelled();
        }
        self.rounds_done = true;
        self.model_calls = self.model_calls.saturating_add(1);
        let (prompt_tokens, completion, context, estimated) = match out.usage {
            Some(u) => (u.prompt_tokens, u.completion_tokens, u.prompt_tokens.saturating_add(u.completion_tokens), false),
            None => {
                let reply = byob_llm::estimate_tokens(&out.content).saturating_add(byob_llm::estimate_tokens(&out.reasoning));
                let sent = byob_llm::estimate_history_tokens(&request).saturating_add(byob_llm::budget::estimate_tools_tokens(wire_specs));
                (0, 0, to_u64(sent.saturating_add(reply)), true)
            }
        };
        self.add_usage(prompt_tokens, completion);
        self.context_tokens = context;
        let engine_sample = self.collect_engine_metrics(out.timings, prompt_tokens, track_wv_health);
        if let Some(tim) = out.timings {
            log::debug!(
                "wv-serve timings (chat={} call={}): tok/s={:?} decode_tok/s={:?} ttft_ms={:?} mean_tau={:?}",
                self.s.chat,
                self.model_calls,
                tim.tok_per_s,
                tim.decode_tok_per_s,
                tim.ttft_ms,
                tim.mean_tau,
            );
        }
        self.emit(TurnEvent::Usage { id, prompt: prompt_tokens, completion, context, estimated, engine: engine_sample });
        Ok(out)
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
    fn collect_engine_metrics(
        &mut self,
        timings: Option<byob_llm::Timings>,
        prompt_tokens: u64,
        track_wv_health: bool,
    ) -> Option<byob_protocol::EngineMetrics> {
        let after_health = if track_wv_health { self.s.llm.wv_health_counters() } else { None };
        if timings.is_none() && after_health.is_none() {
            return None;
        }
        let (d_rounds, d_acc, d_flips, d_hits) = match (self.last_wv_health, after_health) {
            (Some(h0), Some(h1)) => (
                h1.spec_rounds.saturating_sub(h0.spec_rounds),
                h1.spec_accepted.saturating_sub(h0.spec_accepted),
                h1.tool_call_greedy_flips.saturating_sub(h0.tool_call_greedy_flips),
                h1.prefix_cache_hits.saturating_sub(h0.prefix_cache_hits),
            ),
            _ => (0, 0, 0, 0),
        };
        if let Some(h1) = after_health {
            self.last_wv_health = Some(h1);
        }
        let dec = timings.and_then(|t| t.decode_tok_per_s.or(t.tok_per_s)).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);
        let ttft_ms = timings.and_then(|t| t.ttft_ms).filter(|v| v.is_finite() && *v > 0.0).unwrap_or(0.0);
        let al = timings
            .and_then(|t| t.mean_tau)
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or_else(|| if d_rounds > 0 { d_acc as f64 / d_rounds as f64 } else { 0.0 });
        let last_prefix_hit = d_hits > 0;
        let last_prefill_tps = if !last_prefix_hit && ttft_ms >= 1.0 && prompt_tokens > 0 {
            ((prompt_tokens as f64) / (ttft_ms / 1000.0)).clamp(0.0, f64::from(u32::MAX)).round() as u32
        } else {
            0
        };
        let (sam_seeds, sam_seeded_tokens) = self.s.sam.as_ref().map_or((0, 0), crate::sam_worker::SamHandle::stats);
        Some(byob_protocol::EngineMetrics {
            last_decode_tps_x10: (dec * 10.0).clamp(0.0, f64::from(u32::MAX)).round() as u32,
            peak_decode_tps_x10: (dec * 10.0).clamp(0.0, f64::from(u32::MAX)).round() as u32,
            last_prefill_tps,
            last_ttft_ms: ttft_ms.clamp(0.0, f64::from(u32::MAX)).round() as u32,
            last_al_x100: (al * 100.0).clamp(0.0, f64::from(u32::MAX)).round() as u32,
            last_prefix_hit,
            psam_flips: d_flips,
            sam_seeds,
            sam_seeded_tokens,
            prefix_cache_hits: d_hits,
        })
    }

    /// The reply ended early (the model's output limit, a content filter): say `why` after
    /// what it wrote, so it isn't mistaken for a finished answer (or for nothing at all).
    fn say_cut_off(&mut self, why: &str) {
        // Shown in a paragraph of its own (`Shown` starts one after earlier text).
        let mut shown = Shown::new(self.content_len);
        shown.tail_newlines = self.tail_newlines;
        shown.send(&self.s.inbox, self.s.child, self.s.entry, why.to_owned(), String::new());
        self.content_len = shown.len;
        self.tail_newlines = shown.tail_newlines;
        let note = format!("{}{why}", if self.content.trim().is_empty() { "" } else { "\n\n" });
        self.content.push_str(&note);
        self.answer.push_str(&note);
    }

    fn add_usage(&mut self, prompt: u64, completion: u64) {
        self.usage.prompt_tokens = self.usage.prompt_tokens.saturating_add(prompt);
        self.usage.completion_tokens = self.usage.completion_tokens.saturating_add(completion);
    }

    /// Run one round's calls and return their results in order. Calls of concurrent tools
    /// (`Tool::concurrent`, e.g. `delegate`) start first, each on a thread of its own; the
    /// other calls run one after another meanwhile, in order.
    fn call_all(&mut self, calls: &[ToolCall]) -> Vec<String> {
        let mut results: Vec<Option<String>> = vec![None; calls.len()];
        let mut running: Vec<(usize, Started)> = Vec::new();
        for (i, call) in calls.iter().enumerate() {
            if self.tools.get(call.name.trim()).is_some_and(|t| t.concurrent()) {
                match self.open(call).and_then(|o| self.start(o)) {
                    Ok(started) => running.push((i, started)),
                    Err(text) => results[i] = Some(text),
                }
            }
        }
        for (i, call) in calls.iter().enumerate() {
            if results[i].is_none() && !running.iter().any(|r| r.0 == i) {
                results[i] = Some(self.call(call));
            }
        }
        for (i, started) in running {
            // The call's thread always answers; a closed channel means it crashed.
            let (output, ops, owned, views, images) =
                started.done.recv().unwrap_or_else(|_| (ToolOutput::err("the tool crashed"), Vec::new(), false, Vec::new(), Vec::new()));
            let mut opened = started.opened;
            attach_views(&mut opened.step, views);
            results[i] = Some(self.close(opened, output, ops, owned, images));
        }
        results.into_iter().map(Option::unwrap_or_default).collect()
    }

    /// Count a call against the turn's limit. `Some(refusal)` if it is over.
    fn count_call(&mut self) -> Option<String> {
        self.calls = self.calls.saturating_add(1);
        let max = self.s.max_calls;
        (self.calls > max).then(|| format!(
            "Not run: the limit of {max} tool calls per turn is reached. Answer with what you have; if there's more to do, say where you stopped: the user can say continue, or raise \"Tool calls per turn\" in the chat's settings."
        ))
    }

    /// Bound a result (already within the per-call cap) by what is left of the turn's
    /// output budget.
    fn charge(&mut self, text: String) -> String {
        let remaining = crate::limits::output_budget(self.s.max_calls).saturating_sub(self.output_used);
        let text = cap(text, remaining, "this turn's tool output budget is used up; answer with what you have");
        self.output_used = self.output_used.saturating_add(text.len());
        text
    }

    /// Run one call and return what the model sees.
    fn call(&mut self, call: &ToolCall) -> String {
        let mut opened = match self.open(call) {
            Ok(o) => o,
            Err(text) => return text,
        };
        let host = self.host(&opened.step);
        let asker = self.asker(&opened.step);
        let views = Mutex::new(Vec::new());
        let images = Mutex::new(Vec::new());
        let ctx = ToolContext::new(self.s.workspace.as_path(), &self.s.cancel)
            .with_journal(&self.journal)
            .with_turn(&self.turn_id)
            .with_chat(&self.s.chat)
            .with_asker(&asker)
            .with_env(&self.s.env)
            .with_host(&host)
            .with_views(&views)
            .with_images(&images);
        let output = catch_unwind(AssertUnwindSafe(|| opened.tool.run(&opened.args, &ctx))).unwrap_or_else(|_| ToolOutput::err("the tool crashed"));
        let ops = self.journal.take();
        let owned = host.owns_step.load(Ordering::Relaxed);
        attach_views(&mut opened.step, views.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner));
        let images = images.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.close(opened, output, ops, owned, images)
    }

    /// Start a concurrent call on a thread of its own (with its own undo journal).
    fn start(&mut self, opened: Opened) -> Result<Started, String> {
        let host = self.host(&opened.step);
        let asker = self.asker(&opened.step);
        let (tool, args) = (Arc::clone(&opened.tool), opened.args.clone());
        let (workspace, cancel, chat, env) = (Arc::clone(&self.s.workspace), Arc::clone(&self.s.cancel), self.s.chat.clone(), Arc::clone(&self.s.env));
        let turn_id = Arc::clone(&self.turn_id);
        let tag = format!("{}-c{}", self.s.entry, opened.step.id);
        let (tx, rx) = channel();
        let spawned = thread::Builder::new().name("byob-tool".into()).spawn(move || {
            let journal = Journal::new(workspace.as_path(), &tag);
            let views = Mutex::new(Vec::new());
            let images = Mutex::new(Vec::new());
            let ctx = ToolContext::new(workspace.as_path(), &cancel)
                .with_journal(&journal)
                .with_turn(&turn_id)
                .with_chat(&chat)
                .with_asker(&asker)
                .with_env(&env)
                .with_host(&host)
                .with_views(&views)
                .with_images(&images);
            let output = catch_unwind(AssertUnwindSafe(|| tool.run(&args, &ctx))).unwrap_or_else(|_| ToolOutput::err("the tool crashed"));
            let views = views.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
            let images = images.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = tx.send((output, journal.take(), host.owns_step.load(Ordering::Relaxed), views, images));
        });
        match spawned {
            Ok(_) => Ok(Started { opened, done: rx }),
            Err(e) => Ok(Started { done: failed_now(format!("couldn't start the tool: {e}")), opened }),
        }
    }

    fn asker(&self, step: &Step) -> TurnAsker {
        TurnAsker {
            inbox: self.s.inbox.clone(),
            child: self.s.child,
            entry: self.s.entry,
            step_ids: Arc::clone(&self.s.step_ids),
            cancel: Arc::clone(&self.s.cancel),
            tool: step.tool.clone(),
            at: self.content_len,
            host: Some(step.clone()),
        }
    }

    fn host(&self, step: &Step) -> TurnHost {
        TurnHost {
            entry: self.s.entry,
            step_id: step.id,
            at: step.at,
            inbox: self.s.inbox.clone(),
            cancel: Arc::clone(&self.s.cancel),
            workspace: Arc::clone(&self.s.workspace),
            chat: self.s.chat.clone(),
            step_ids: Arc::clone(&self.s.step_ids),
            env: Arc::clone(&self.s.env),
            tools: self.tools.clone(),
            hooks: self.s.hooks.clone(),
            child: self.s.child.is_some(),
            owns_step: AtomicBool::new(false),
            vision: self.s.vision.clone(),
            review_parent: if self.s.child.is_some() { crate::review::Parent::default() } else { crate::review::Parent::of(&self.said, &self.called) },
            review_denied: Arc::clone(&self.review_denied),
        }
    }

    /// Check a call (stop, limit, known tool, arguments, repeats), show its step, run the
    /// `before_tool_call` hooks and the permission gate. `Err` is the result for the model.
    fn open(&mut self, call: &ToolCall) -> Result<Opened, String> {
        if self.cancelled() {
            return Err("Stopped by the user.".into());
        }
        if let Some(refused) = self.count_call() {
            return Err(refused);
        }
        let name = call.name.trim().to_owned();
        let Some(tool) = self.tools.get(&name).filter(|_| self.offered.contains(&name)).cloned() else {
            self.failed_step(&name, format!("Unknown tool {name:?}"), ToolAccess::Read, "no such tool");
            let known: Vec<&str> = self.offered.iter().map(String::as_str).collect();
            return Err(format!("Error: there is no tool called {name:?}. Available tools: {}.", known.join(", ")));
        };
        let mut args = match parse_arguments(&call.arguments) {
            Ok(args) => args,
            Err(e) => {
                self.failed_step(&name, format!("{name}: unreadable arguments"), ToolAccess::Read, &e);
                return Err(format!("Error: {e}. Call {name} again with a JSON object matching its parameters."));
            }
        };
        let key = format!("{name}:{args}");
        if let Some(earlier) = self.seen.get(&key).filter(|_| !tool.repeatable(&args)) {
            self.repeats = self.repeats.saturating_add(1);
            return Err(format!(
                "You already called {name} with exactly these arguments in this turn. The result was:\n{}\nDon't repeat it; continue with something else or answer.",
                prefix(earlier, REPEAT_QUOTE)
            ));
        }
        let (title, access, preview, ask) = self.describe(tool.as_ref(), &name, &args);
        let mut step = Step {
            id: self.s.step_ids.fetch_add(1, Ordering::Relaxed),
            tool: name.clone(),
            title,
            access,
            status: StepStatus::Running,
            detail: one_line(&args.to_string(), DETAIL_CHARS),
            changes: Vec::new(),
            at: self.content_len,
            preview,
            media: Vec::new(),
            artifacts: Vec::new(),
            delegation: None,
            ask,
            views: vec![],
            review: None,
        };
        self.emit(TurnEvent::Step { id: self.s.entry, step: step.clone() });
        // Plugins first (they may change the arguments, decide, or ask), then the gate.
        let mut hook_ctx = hooks::ToolCallCtx {
            tool: &name,
            args: &mut args,
            access,
            chat: &self.s.chat,
            workspace: self.s.workspace.as_path(),
            child: self.s.child.is_some(),
        };
        let decision = self.s.hooks.before_tool_call(&mut hook_ctx, &self.s.cancel);
        if format!("{name}:{args}") != key {
            // New arguments: the gate and the card judge the call that will actually run.
            (step.title, step.access, step.preview, step.ask) = self.describe(tool.as_ref(), &name, &args);
            step.detail = one_line(&args.to_string(), DETAIL_CHARS);
        }
        let verdict = match decision {
            Decision::Deny(message) => Verdict::Deny(message),
            Decision::Allow if step.ask.as_ref().is_none_or(|a| !a.always) => Verdict::Allow,
            Decision::Ask(message) => {
                let text = if message.is_empty() { "A plugin asks you to confirm this call.".to_owned() } else { prefix(&message, MAX_ASK_TEXT).to_owned() };
                let warning = step.ask.take().and_then(|a| a.warning);
                step.ask = Some(Box::new(Ask { text, warning, always: true, choice: None, card: None }));
                // A plugin asked for a person: no reviewer answers it.
                self.confirm_gate(&mut step, &args, false)
            }
            Decision::Allow | Decision::Continue if step.ask.as_ref().is_some_and(|a| a.always) => self.confirm_gate(&mut step, &args, true),
            Decision::Allow | Decision::Continue => self.gate(&mut step, Some(&args)),
        };
        // For later reviews: what was called (never what came back).
        if self.called.len() < crate::review::MAX_CALLS_KEPT {
            self.called.push(crate::review::Called::new(&name, &args));
        }
        if let Some(reason) = verdict.denied() {
            step.status = StepStatus::Denied;
            step.detail = one_line(&reason, DETAIL_CHARS);
            self.emit(TurnEvent::Step { id: self.s.entry, step });
            if self.cancelled() {
                return Err("Stopped by the user.".into());
            }
            return Err(format!("Not run: {reason}. Don't retry this call; tell the user what you would have done."));
        }
        Ok(Opened { tool, name, args, key, step })
    }

    /// After a call: undo information, the `after_tool_call` hooks, the step's final state,
    /// and the text the model gets. `owned`: the tool reported its step itself.
    fn close(&mut self, opened: Opened, mut output: ToolOutput, ops: Vec<UndoOp>, owned: bool, images: Vec<String>) -> String {
        let Opened { tool, name, args, key, mut step } = opened;
        // Images the tool showed (ToolContext::show_image) or returned (ToolOutput::images).
        let mut images = images;
        images.append(&mut output.images);
        let showed_images = !images.is_empty() && !output.failed;
        if showed_images {
            self.route_images(&args, images, &mut output);
        }
        let (ops, complete) = crate::steps::undo_ops(ops, &output.changes);
        if !ops.is_empty() || !complete {
            self.emit(TurnEvent::Undo { id: self.s.entry, ops, complete });
        }
        *self.ran.entry(name.clone()).or_default() += 1;
        // Hooks see the call's result within the per-call cap; what they leave is charged
        // against the turn's budget (a hook's replacement is capped like the tool's own).
        let capped = cap_call(output.text);
        let mut text = capped.clone();
        let mut hook_ctx = hooks::AfterCtx {
            tool: &name,
            args: &args,
            result: &mut text,
            failed: output.failed,
            views: &mut step.views,
            chat: &self.s.chat,
            workspace: self.s.workspace.as_path(),
            child: self.s.child.is_some(),
        };
        self.s.hooks.after_tool_call(&mut hook_ctx, &self.s.cancel);
        let text = if text == capped { text } else { cap_call(text) };
        let mut text = self.charge(text);
        if !owned {
            step.status = if output.failed { StepStatus::Failed } else { StepStatus::Done };
            if !output.failed {
                let done = catch_unwind(AssertUnwindSafe(|| tool.title(&args))).unwrap_or_else(|_| name.clone());
                step.title = one_line(&done, DETAIL_CHARS);
            }
            step.detail = one_line(&text, DETAIL_CHARS);
            step.changes = output.changes.iter().map(|c| display_change(c, &self.s.workspace)).collect();
            step.media = crate::attachments::media_for_changes(&output.changes, &self.s.workspace);
            if !output.failed {
                step.artifacts = byob_tools::artifact::for_call(&self.s.workspace, &self.s.chat, &output.changes, &step.media);
            }
            self.emit(TurnEvent::Step { id: self.s.entry, step });
        }
        if output.failed && !text.starts_with("Error") {
            text.insert_str(0, "Error: ");
        } else if !output.failed {
            self.seed_sam(&name, &args, &output.changes, &text);
        }
        if !showed_images {
            // Looking at an image again is allowed (it may have left the context).
            self.seen.insert(key, text.clone());
        }
        text
    }

    /// Session id for wv-serve persistent SAM: top-level chat turns only (subagents never
    /// share or reset the parent chat's session SAM).
    fn sam_session(&self) -> Option<&str> {
        (self.s.plan.sam && self.s.child.is_none()).then_some(self.s.chat.as_str())
    }

    /// Best-effort asynchronous warm-seeding of `wv-serve`'s session `p-SAM` from read,
    /// created, modified, or moved workspace files (capped at `<= 32 KiB` per file so
    /// dual-codec seeding stays within SAM's rolling capacity). Failures never disrupt a turn.
    fn seed_sam(&mut self, tool_name: &str, args: &Value, changes: &[byob_tools::FileChange], text: &str) {
        let Some(session) = self.sam_session().map(str::to_owned) else { return };
        let mut seeded_file = false;
        let mut dispatch = |content: String| {
            if let Some(sam) = &self.s.sam {
                if sam.seed(self.s.llm.clone(), session.clone(), content, false) {
                    self.sam_pending = true;
                }
            } else {
                let _ = self.s.llm.sam_seed(&session, &content, false);
            }
        };
        for change in changes.iter().take(4) {
            let path = match change {
                byob_tools::FileChange::Created(p) | byob_tools::FileChange::Modified(p) | byob_tools::FileChange::Moved { to: p, .. } => p,
                byob_tools::FileChange::Deleted(_) => continue,
            };
            if let Some(content) = read_sam_seed_file(path) {
                dispatch(content);
                seeded_file = true;
            }
        }
        // `read_file` returns no `FileChange`, and its tool output is capped/annotated at 16 KiB;
        // seed the clean <= 32 KiB file directly from disk so dual-codec JSON-escaped & Baker
        // identifier matches stay 100% intact.
        if !seeded_file
            && tool_name == "read_file"
            && let Some(rel) = args.get("path").and_then(Value::as_str).filter(|s| !s.is_empty())
            && let Ok(resolved) = byob_tools::sandbox::resolve_follow(&self.s.workspace, rel)
            && let Some(content) = read_sam_seed_file(&resolved.abs)
        {
            dispatch(content);
            seeded_file = true;
        }
        if !seeded_file && text.len() >= 64 {
            let body = if text.starts_with("File: ") { text.split_once("\n---\n").map_or(text, |(_, b)| b) } else { text };
            dispatch(body.to_owned());
        }
    }

    /// Images a call showed: to this turn's model if it can see (after the round's
    /// results), else to the `vision` model role, whose answer joins the result. A model
    /// that can't see and no vision role: the call fails, saying so.
    fn route_images(&mut self, args: &Value, images: Vec<String>, output: &mut ToolOutput) {
        let quality = self.s.plan.image_quality;
        let images: Vec<String> = images.into_iter().take(MAX_TOOL_IMAGES).map(|u| byob_tools::images::compress_data_url(&u, quality)).collect();
        let sees = match self.s.plan.vision {
            Some(v) => v,
            // Unknown: a vision role is the safer bet (a server without vision errors).
            None => self.s.vision.is_none(),
        };
        if sees {
            output.text.push_str("\n(The image is attached below. Later turns don't keep it: look again if you need it.)");
            self.round_images.extend(images);
            return;
        }
        let Some(vision) = self.s.vision.clone() else {
            output.failed = true;
            output.text = "This model can't see images, and no vision model is set up (a \"vision\" model role in settings). Tell the user; work from the text instead if you can.".into();
            return;
        };
        let question = args.get("question").and_then(Value::as_str).map(str::trim).filter(|q| !q.is_empty()).unwrap_or(VISION_QUESTION);
        match ask_vision(&vision, question, images, &self.s.cancel) {
            Ok(answer) => {
                let asked = if question == VISION_QUESTION { String::new() } else { format!(" for \"{}\"", one_line(question, 200)) };
                output.text.push_str(&format!("\nThe vision model looked at it{asked}:\n{answer}"));
            }
            Err(e) => {
                output.failed = true;
                output.text = format!("The vision model couldn't look at it: {e}");
            }
        }
    }

    /// The images of this round's calls, for the model, after their results: as a user
    /// message (tool messages can't carry images on most servers), or in prompt mode with
    /// the last result (which is a user message already).
    fn show_round_images(&mut self, prompt: bool) {
        if self.round_images.is_empty() {
            return;
        }
        let images = std::mem::take(&mut self.round_images);
        self.tool_images.add(&images);
        match self.messages.last_mut().filter(|m| prompt && m.role == "user") {
            Some(last) => last.images.extend(images),
            None => self.messages.push(ChatMessage::user_with_images("[The image(s) from the tool results above]", images)),
        }
        // Tool images have their own budget: the earlier messages' attachments stay as sent.
        self.tool_images.drop_old(&mut self.messages, MAX_LIVE_IMAGES);
    }

    /// A call's title, access, preview and must-confirm card, from its arguments. Tool code
    /// is not ours to trust either: a panic in any of these fails safe.
    fn describe(&self, tool: &dyn Tool, name: &str, args: &Value) -> (String, ToolAccess, Option<byob_protocol::Preview>, Option<Box<Ask>>) {
        let title = catch_unwind(AssertUnwindSafe(|| tool.pending_title(args))).unwrap_or_else(|_| name.to_owned());
        // If access() can't say, assume the most dangerous.
        let access = catch_unwind(AssertUnwindSafe(|| tool.access(args))).map_or(ToolAccess::Execute, to_protocol);
        let preview = catch_unwind(AssertUnwindSafe(|| tool.preview(args, self.s.workspace.as_path()))).ok().flatten().map(crate::steps::bound_preview);
        // A call a person must confirm every time (installing system-wide).
        let mut ask = catch_unwind(AssertUnwindSafe(|| tool.always_ask(args)))
            .unwrap_or_else(|_| Some("this tool must be confirmed".into()))
            .map(|w| Box::new(Ask { text: String::new(), warning: Some(prefix(&w, MAX_ASK_TEXT).to_owned()), always: true, choice: None, card: None }));
        let mut preview = preview;
        // A must-confirm card in the tool's own words: its fields are the whole preview.
        if let Some(a) = &mut ask
            && let Some(card) = catch_unwind(AssertUnwindSafe(|| tool.card(args))).ok().flatten()
        {
            preview = Some(byob_protocol::Preview::Args { fields: card_fields(card.fields), code: None, more: 0 });
            let words = card.words;
            a.card = Some(byob_protocol::CardWords {
                access: one_line(&words.access, DETAIL_CHARS),
                allow: words.allow.map(|l| one_line(&l, 40)),
                deny: words.deny.map(|l| one_line(&l, 40)),
            });
        }
        (one_line(&title, DETAIL_CHARS), access, preview, ask)
    }

    /// The gate for a card only a person may answer: its arguments are shown in full (the
    /// ordinary preview is cut), and a call with more than a person can be shown is refused
    /// rather than approved unread. Tools with their own preview (a diff) keep it; a tool's
    /// own account in words (an args preview that isn't the default one, like a routine's
    /// "When: Every day at 8:00 AM") comes first, above the arguments in full.
    /// `reviewable`: in the Reviewed mode the reviewer may answer it.
    fn confirm_gate(&mut self, step: &mut Step, args: &Value, reviewable: bool) -> Verdict {
        let review = reviewable.then_some(args);
        // The tool's own card says it all, in words a person reads (see `Tool::card`).
        if step.ask.as_ref().is_some_and(|a| a.card.is_some()) {
            return self.gate(step, review);
        }
        if matches!(step.preview, None | Some(byob_protocol::Preview::Args { .. })) {
            let default = Some(crate::steps::bound_preview(byob_tools::preview::args(args)));
            let words = match step.preview.take() {
                Some(byob_protocol::Preview::Args { fields, .. })
                    if Some(byob_protocol::Preview::Args { fields: fields.clone(), code: None, more: 0 }) != default =>
                {
                    fields
                }
                _ => Vec::new(),
            };
            match byob_tools::preview::full_args(args) {
                Ok(byob_protocol::Preview::Args { fields, code, more }) if !words.is_empty() => {
                    step.preview = Some(byob_protocol::Preview::Args { fields: words.into_iter().chain(fields).collect(), code, more });
                }
                Ok(p) => step.preview = Some(p),
                Err(bytes) => {
                    return Verdict::Deny(format!(
                        "its arguments are {} KB, too long to show in full on the card a person must approve (the limit is {} KB); make it shorter",
                        bytes.div_ceil(1024),
                        byob_tools::preview::MAX_CONFIRM_BYTES / 1024
                    ));
                }
            }
        }
        self.gate(step, review)
    }

    /// Ask the engine for permission; blocks until answered or the turn is cancelled. With
    /// `args` (the call's arguments) the call may be reviewed: if the engine says so, the
    /// reviewer model is asked here first; an approval runs the call ("Reviewed: …" on the
    /// step), anything else asks the user, the card showing the reviewer's reason.
    fn gate(&mut self, step: &mut Step, args: Option<&Value>) -> Verdict {
        let verdict = self.ask_engine(step, args.is_some());
        let Verdict::Review(by) = verdict else { return verdict };
        let review = match args {
            Some(args) => match self.before_review(step, args) {
                Some(r) => r,
                None => {
                    // The row says the reviewer is being asked (the call hasn't run).
                    step.review = Some(Review { decision: ReviewDecision::Pending, reason: String::new() });
                    self.emit(TurnEvent::Step { id: self.s.entry, step: step.clone() });
                    match self.review(&by, step, args) {
                        Some(r) => {
                            if r.decision == ReviewDecision::Deny {
                                self.review_denied.lock().unwrap_or_else(PoisonError::into_inner).insert(format!("{}:{args}", step.tool), r.reason.clone());
                            }
                            r
                        }
                        None => {
                            step.review = None;
                            return Verdict::Deny("stopped".into());
                        }
                    }
                }
            },
            None => Review { decision: ReviewDecision::Failed, reason: "this call can't be reviewed".into() },
        };
        let approved = review.approved();
        step.review = Some(review);
        if approved {
            self.emit(TurnEvent::Step { id: self.s.entry, step: step.clone() });
            return Verdict::Allow;
        }
        self.ask_engine(step, false)
    }

    /// What decides a reviewable call before the reviewer model is asked, if anything:
    /// byob's command rules ([`crate::review_rules`]: catastrophic commands ask the user,
    /// read-only ones in the sandbox run), a call the reviewer already denied in this reply
    /// (not put to it again), or [`crate::review::MAX_DENIALS`] denials in this reply (the
    /// rest ask the user directly).
    fn before_review(&self, step: &Step, args: &Value) -> Option<Review> {
        let tool = self.tools.get(&step.tool).cloned();
        let runs = tool.and_then(|t| catch_unwind(AssertUnwindSafe(|| t.runs(args))).ok().flatten());
        if let Some(runs) = &runs
            && let Some(command) = &runs.command
        {
            let read_only_ok = runs.posix && runs.sandboxed && !runs.network;
            let home = std::env::var("HOME").ok().or_else(|| std::env::var("USERPROFILE").ok());
            match crate::review_rules::check(command, read_only_ok, home.as_deref()) {
                crate::review_rules::Verdict::Catastrophic(why) => {
                    return Some(Review {
                        decision: ReviewDecision::Deny,
                        reason: format!("byob's rules always ask you about this, without a reviewer: it {why}"),
                    });
                }
                crate::review_rules::Verdict::ReadOnly(what) => {
                    return Some(Review { decision: ReviewDecision::Approve, reason: format!("{what}, approved by byob's rules without a reviewer") });
                }
                crate::review_rules::Verdict::Unknown => {}
            }
        }
        if let Some(r) = crate::review::unreviewable(args) {
            return Some(r);
        }
        let denied = self.review_denied.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(why) = denied.get(&format!("{}:{args}", step.tool)) {
            return Some(Review {
                decision: ReviewDecision::Deny,
                reason: one_line(&format!("it denied this same call earlier in this reply: {why}"), byob_protocol::review::MAX_REVIEW_REASON_CHARS),
            });
        }
        if denied.len() >= crate::review::MAX_DENIALS {
            return Some(Review {
                decision: ReviewDecision::Failed,
                reason: format!("it denied {} calls in this reply; asking you directly", crate::review::MAX_DENIALS),
            });
        }
        None
    }

    fn ask_engine(&self, step: &Step, reviewable: bool) -> Verdict {
        let (reply, answer) = channel();
        self.emit(TurnEvent::Gate { id: self.s.entry, step: step.clone(), reply, reviewable });
        wait_verdict(&answer, &self.s.cancel)
    }

    /// Have `by` review the call of `step`. `None`: the turn was stopped meanwhile.
    fn review(&mut self, by: &crate::review::Reviewer, step: &Step, args: &Value) -> Option<Review> {
        let runs = self.tools.get(&step.tool).cloned().and_then(|t| catch_unwind(AssertUnwindSafe(|| t.runs(args))).ok().flatten());
        let call = crate::review::Call {
            tool: &step.tool,
            access: step.access,
            args,
            workspace: self.s.workspace.as_path(),
            warning: step.ask.as_ref().and_then(|a| a.warning.as_deref()),
            runs: runs.as_ref(),
            container: self.s.env.container == Some(true),
            said: &self.said,
            calls: &self.called,
            parent: self.s.review_parent.as_ref(),
        };
        let (outcome, usage) = crate::review::review(by, &call, &self.s.cancel);
        if usage.prompt_tokens > 0 || usage.completion_tokens > 0 {
            // In the reply's stats too, so a reloaded chat counts it (as automatic
            // compactions are).
            self.add_usage(usage.prompt_tokens, usage.completion_tokens);
            self.model_calls = self.model_calls.saturating_add(1);
            self.emit(TurnEvent::Spent { id: self.s.entry, prompt: usage.prompt_tokens, completion: usage.completion_tokens });
        }
        match outcome {
            crate::review::Outcome::Done(r) => Some(r),
            crate::review::Outcome::Stopped => None,
        }
    }

    /// A call the reply was cut off in (at the output limit): not run; the model is told
    /// to make it smaller.
    fn refuse_cut_call(&mut self, call: &ToolCall) -> String {
        if let Some(refused) = self.count_call() {
            return refused;
        }
        let name = call.name.trim();
        self.failed_step(name, format!("{name}: cut off"), ToolAccess::Read, "not run: the reply reached the model's output limit while writing this call");
        format!(
            "Not run: your reply reached the output limit (max tokens) while you were writing this {name} call, so its arguments are incomplete. \
             Make it smaller: write a long file in parts (a first part, then edits that add the rest), or write less before the call."
        )
    }

    /// A step that failed before the tool could run (unknown tool, bad arguments).
    fn failed_step(&self, tool: &str, title: String, access: ToolAccess, detail: &str) {
        let step = Step {
            id: self.s.step_ids.fetch_add(1, Ordering::Relaxed),
            tool: tool.to_owned(),
            title: one_line(&title, DETAIL_CHARS),
            access,
            status: StepStatus::Failed,
            detail: one_line(detail, DETAIL_CHARS),
            changes: Vec::new(),
            at: self.content_len,
            preview: None,
            media: Vec::new(),
            artifacts: Vec::new(),
            delegation: None,
            ask: None,
            views: vec![],
            review: None,
        };
        self.emit(TurnEvent::Step { id: self.s.entry, step });
    }
}

/// Bound one call's result by the per-call cap.
/// The newest user message is a seitan room's messages (see `room_inbox.rs`).
fn last_user_is_room(messages: &[ChatMessage]) -> bool {
    messages.iter().rev().find(|m| m.role == "user").and_then(|m| m.content.as_deref()).is_some_and(|c| c.starts_with(crate::rooms::ROOM_MARK))
}

fn cap_call(text: String) -> String {
    cap(text, MAX_OUTPUT, "the tool's output is longer than one call may return")
}

/// Times a failed model request is tried again.
const MODEL_RETRIES: usize = 2;
/// Pause before trying again after a server error (doubled the second time).
const RETRY_PAUSE: Duration = Duration::from_secs(2);

/// A failed request worth trying again: the server broke (5xx), is busy, or the stream
/// broke. Not a 4xx (the request itself is wrong), a server refusing tools, a refusal, or
/// an unreachable server.
fn retryable(e: &LlmError) -> bool {
    // Refusing tools (forced native mode) is the setup, not a hiccup.
    if adapt::rejects_tools(e) {
        return false;
    }
    match e {
        LlmError::Http { status, .. } => *status >= 500,
        LlmError::Stream(m) => !m.starts_with("encoding request"),
        // Rate-limited or overloaded (Anthropic 429/529): after the pause.
        LlmError::Busy { .. } => true,
        // The model declined; asking again gets the same answer.
        LlmError::Refused(_) => false,
        // An agent CLI that isn't there, or ran its full time: again would be the same.
        LlmError::Agent(_) => false,
        LlmError::BadUrl(_) | LlmError::Transport { .. } => false,
    }
}

/// The server couldn't parse what the model wrote (llama.cpp: "Failed to parse input at
/// pos …", "Failed to parse tool call arguments …").
fn unparsed_reply(e: &str) -> bool {
    let e = e.to_ascii_lowercase();
    e.contains("parse") || e.contains("invalid json") || e.contains("malformed")
}

/// A receiver that already holds a failed output.
fn failed_now(text: String) -> Receiver<(ToolOutput, Vec<UndoOp>, bool, Vec<View>, Vec<String>)> {
    let (tx, rx) = channel();
    let _ = tx.send((ToolOutput::err(text), Vec::new(), false, Vec::new(), Vec::new()));
    rx
}

/// Views a tool attached while running ([`ToolContext::attach_view`], e.g. an MCP App),
/// checked, onto its step.
fn attach_views(step: &mut Step, views: Vec<View>) {
    for view in views {
        match view.check() {
            Ok(()) if step.views.len() < byob_protocol::view::MAX_STEP_VIEWS => step.views.push(view),
            Ok(()) => log::warn!("step {}: too many views; {} dropped", step.id, view.kind),
            Err(e) => log::warn!("step {}: view {} dropped: {e}", step.id, view.kind),
        }
    }
}

/// Most characters of a question's text or warning on an approval card.
const MAX_ASK_TEXT: usize = 1500;

/// Lets a running tool ask the user (a [`Question`]): an extra step with an approval card,
/// decided by the engine like any call, except that grants never answer it.
struct TurnAsker {
    inbox: Sender<Input>,
    child: Option<u64>,
    entry: u64,
    step_ids: Arc<AtomicU64>,
    cancel: Arc<AtomicBool>,
    /// The asking tool's name.
    tool: String,
    at: usize,
    /// The asking call's own step: its question shows there (one row, not a second one
    /// that stays after the answer). `None`: a step of its own (nothing called).
    host: Option<Step>,
}

impl Asker for TurnAsker {
    fn ask(&self, q: &Question) -> Answer {
        let ask = Some(Box::new(Ask {
            text: prefix(&q.text, MAX_ASK_TEXT).to_owned(),
            warning: q.warning.as_deref().map(|w| prefix(w, MAX_ASK_TEXT).to_owned()),
            always: q.always_ask,
            choice: None,
            card: None,
        }));
        let mut step = match &self.host {
            Some(h) => Step {
                title: one_line(&q.title, DETAIL_CHARS),
                access: to_protocol(q.access),
                status: StepStatus::Running,
                detail: one_line(&q.text, DETAIL_CHARS),
                ask,
                ..h.clone()
            },
            None => Step {
                id: self.step_ids.fetch_add(1, Ordering::Relaxed),
                tool: self.tool.clone(),
                title: one_line(&q.title, DETAIL_CHARS),
                access: to_protocol(q.access),
                status: StepStatus::Running,
                detail: one_line(&q.text, DETAIL_CHARS),
                changes: Vec::new(),
                at: self.at,
                preview: None,
                media: Vec::new(),
                artifacts: Vec::new(),
                delegation: None,
                ask,
                views: vec![],
                review: None,
            },
        };
        emit_to(&self.inbox, self.child, TurnEvent::Step { id: self.entry, step: step.clone() });
        let (reply, answer) = channel();
        emit_to(&self.inbox, self.child, TurnEvent::Gate { id: self.entry, step: step.clone(), reply, reviewable: false });
        let verdict = wait_verdict(&answer, &self.cancel);
        let answer = match &verdict {
            Verdict::Allow => Answer::AutoYes,
            Verdict::Deny(_) | Verdict::Review(_) => Answer::AutoNo,
            Verdict::Answered(true) | Verdict::Replied(_) => Answer::Yes,
            Verdict::Answered(false) => Answer::No,
        };
        match (&self.host, answer.allowed()) {
            // Yes: the call's own row again, running (it finishes it).
            (Some(h), true) => step = Step { status: StepStatus::Running, ..h.clone() },
            _ => {
                step.status = if answer.allowed() { StepStatus::Done } else { StepStatus::Denied };
                if let Some(reason) = verdict.denied() {
                    step.detail = one_line(&reason, DETAIL_CHARS);
                }
            }
        }
        emit_to(&self.inbox, self.child, TurnEvent::Step { id: self.entry, step });
        answer
    }

    /// A question card: like [`Asker::ask`]'s card, but only a person answers it (no policy
    /// or `--auto-approve`), with the options or their own text.
    fn ask_user(&self, q: &UserQuestion) -> UserReply {
        let options: Vec<String> =
            q.options.iter().take(byob_protocol::MAX_CHOICE_OPTIONS).map(|o| prefix(o, byob_protocol::MAX_ANSWER_CHARS).to_owned()).collect();
        let mut step = Step {
            id: self.step_ids.fetch_add(1, Ordering::Relaxed),
            tool: self.tool.clone(),
            title: one_line(&q.question, DETAIL_CHARS),
            access: ToolAccess::Read,
            status: StepStatus::Running,
            detail: String::new(),
            changes: Vec::new(),
            at: self.at,
            preview: None,
            media: Vec::new(),
            artifacts: Vec::new(),
            delegation: None,
            ask: Some(Box::new(Ask {
                text: prefix(&q.question, MAX_ASK_TEXT).to_owned(),
                warning: None,
                always: true,
                choice: Some(Choice { options, free_text: q.free_text, answer: None }),
                card: None,
            })),
            views: vec![],
            review: None,
        };
        emit_to(&self.inbox, self.child, TurnEvent::Step { id: self.entry, step: step.clone() });
        let (reply, answer) = channel();
        emit_to(&self.inbox, self.child, TurnEvent::Gate { id: self.entry, step: step.clone(), reply, reviewable: false });
        let verdict = wait_verdict(&answer, &self.cancel);
        let reply = match verdict {
            Verdict::Replied(text) => UserReply::Answered(text),
            // An older client's Allow: no text to give.
            Verdict::Answered(true) | Verdict::Allow => UserReply::Answered(String::new()),
            Verdict::Answered(false) => UserReply::Skipped,
            Verdict::Deny(_) | Verdict::Review(_) => UserReply::NoOne,
        };
        match &reply {
            UserReply::Answered(text) => {
                step.status = StepStatus::Done;
                step.detail = one_line(text, DETAIL_CHARS);
                if let Some(c) = step.ask.as_mut().and_then(|a| a.choice.as_mut()) {
                    c.answer = Some(text.clone());
                }
            }
            UserReply::Skipped => (step.status, step.detail) = (StepStatus::Denied, "skipped".into()),
            UserReply::NoOne => (step.status, step.detail) = (StepStatus::Denied, "no answer".into()),
        }
        emit_to(&self.inbox, self.child, TurnEvent::Step { id: self.entry, step });
        match reply {
            UserReply::Answered(t) if t.trim().is_empty() => UserReply::Skipped,
            other => other,
        }
    }
}

/// Visible text streamed so far in a turn.
struct Shown {
    /// Bytes sent (for step offsets).
    len: usize,
    /// The next text starts a new paragraph (a later round's text).
    separate: bool,
    /// Newlines the text sent so far ends with (counts towards the paragraph break).
    tail_newlines: usize,
    /// The next reasoning starts a new paragraph (an earlier round's came before it:
    /// otherwise "…key dates.Let me read…" runs together).
    think_separate: bool,
    /// Reasoning was sent.
    reasoned: bool,
    /// Bytes of reasoning sent (with earlier rounds' when set so).
    reasoning_len: usize,
}

impl Shown {
    fn new(len: usize) -> Self {
        Self { len, separate: len > 0, tail_newlines: 0, think_separate: false, reasoned: false, reasoning_len: 0 }
    }

    fn send(&mut self, inbox: &Sender<Input>, child: Option<u64>, id: u64, mut content: String, mut reasoning: String) {
        if content.is_empty() && reasoning.is_empty() {
            return;
        }
        if !reasoning.is_empty() {
            if self.think_separate {
                self.think_separate = false;
                reasoning.insert_str(0, "\n\n");
            }
            self.reasoned = true;
        }
        if !content.is_empty() && self.separate {
            self.separate = false;
            content.insert_str(0, &"\n".repeat(2usize.saturating_sub(self.tail_newlines)));
        }
        if !content.is_empty() {
            let trailing = content.len() - content.trim_end_matches('\n').len();
            self.tail_newlines = if trailing == content.len() { self.tail_newlines.saturating_add(trailing) } else { trailing };
        }
        self.len = self.len.saturating_add(content.len());
        self.reasoning_len = self.reasoning_len.saturating_add(reasoning.len());
        emit_to(inbox, child, TurnEvent::Delta { id, content, reasoning });
    }
}

fn wait_verdict(answer: &Receiver<Verdict>, cancel: &AtomicBool) -> Verdict {
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Verdict::Deny("stopped".into());
        }
        match answer.recv_timeout(APPROVAL_POLL) {
            Ok(v) => return v,
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Verdict::Deny("no answer".into()),
        }
    }
}

fn to_u64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// The tool definitions of a request, by name, except that concurrent tools (`delegate`)
/// come last.
pub(crate) fn specs(tools: &Registry) -> Vec<byob_llm::ToolSpec> {
    let mut out: Vec<byob_llm::ToolSpec> =
        tools.specs().into_iter().map(|s| byob_llm::ToolSpec { name: s.name, description: s.description, parameters: s.parameters }).collect();
    out.sort_by_key(|s| tools.get(&s.name).is_some_and(|t| t.concurrent()));
    out
}

/// Drop empty slots (gaps from sparse stream indices) and give every call a unique id,
/// since some servers omit or reuse them.
fn usable_calls(calls: Vec<ToolCall>, entry: u64) -> Vec<ToolCall> {
    let mut ids = BTreeSet::new();
    let mut out = Vec::new();
    for (i, mut call) in calls.into_iter().enumerate() {
        if call.name.trim().is_empty() && call.arguments.trim().is_empty() {
            continue;
        }
        if call.id.trim().is_empty() || ids.contains(&call.id) {
            call.id = format!("call_{entry}_{i}");
        }
        ids.insert(call.id.clone());
        out.push(call);
    }
    out
}

/// Tool-call arguments are untrusted model output. Empty means no arguments; anything
/// else must be a JSON object.
pub(crate) fn parse_arguments(raw: &str) -> Result<Value, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(Value::Object(serde_json::Map::new()));
    }
    match serde_json::from_str::<Value>(raw) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(other) => Err(format!("the arguments must be a JSON object, not {}", kind(&other))),
        Err(e) => Err(format!("the arguments are not valid JSON ({e})")),
    }
}

fn kind(v: &Value) -> &'static str {
    match v {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

fn to_protocol(a: Access) -> ToolAccess {
    match a {
        Access::Read => ToolAccess::Read,
        Access::Write => ToolAccess::Write,
        Access::Network => ToolAccess::Network,
        Access::Execute => ToolAccess::Execute,
    }
}

fn display_path(p: &Path, workspace: &Path) -> String {
    p.strip_prefix(workspace).unwrap_or(p).display().to_string()
}

fn display_change(c: &byob_tools::FileChange, workspace: &Path) -> FileChange {
    let d = |p: &Path| display_path(p, workspace);
    match c {
        byob_tools::FileChange::Created(p) => FileChange::Created { path: d(p) },
        byob_tools::FileChange::Modified(p) => FileChange::Modified { path: d(p) },
        byob_tools::FileChange::Deleted(p) => FileChange::Deleted { path: d(p) },
        byob_tools::FileChange::Moved { from, to } => FileChange::Moved { from: d(from), to: d(to) },
    }
}

/// Read up to 32 KiB of UTF-8 text from a workspace file for best-effort `p-SAM` seeding.
fn read_sam_seed_file(path: &Path) -> Option<String> {
    use std::io::Read as _;
    const MAX_BYTES: u64 = 32 * 1024;
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_BYTES).read_to_end(&mut buf).ok()?;
    if buf.is_empty() || buf.contains(&0) {
        return None;
    }
    match String::from_utf8(buf) {
        Ok(s) => Some(s),
        Err(e) => {
            let valid = e.utf8_error().valid_up_to();
            let bytes = e.into_bytes();
            (valid > 0 && valid.saturating_add(4) >= bytes.len())
                .then(|| bytes.get(..valid).and_then(|s| std::str::from_utf8(s).ok()).map(str::to_owned))
                .flatten()
        }
    }
}

/// Most fields on a tool's own card, and most characters of one (a routine's whole
/// instructions fit).
const CARD_FIELDS: usize = 16;
const CARD_FIELD_CHARS: usize = 8 * 1024;

/// A tool's card fields, capped (tool code is untrusted too).
fn card_fields(fields: Vec<(String, String)>) -> Vec<(String, String)> {
    fields.into_iter().take(CARD_FIELDS).map(|(k, v)| (one_line(&k, 60), v.chars().take(CARD_FIELD_CHARS).collect())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_parsed_defensively() {
        assert_eq!(parse_arguments("").unwrap(), serde_json::json!({}));
        assert_eq!(parse_arguments(" {\"a\":1} ").unwrap(), serde_json::json!({"a":1}));
        assert!(parse_arguments("{\"a\":").unwrap_err().contains("not valid JSON"));
        assert!(parse_arguments("[1]").unwrap_err().contains("an array"));
        assert!(parse_arguments("\"x\"").unwrap_err().contains("a string"));
    }

    #[test]
    fn calls_get_unique_ids_and_gaps_are_dropped() {
        let call = |id: &str, name: &str| ToolCall { id: id.into(), name: name.into(), arguments: String::new() };
        let out = usable_calls(vec![call("a", "x"), call("", ""), call("a", "y"), call("", "z")], 9);
        let ids: Vec<_> = out.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a", "call_9_2", "call_9_3"]);
    }

    #[test]
    fn changes_are_shown_relative_to_the_workspace() {
        let ws = Path::new("/w");
        let c = display_change(&byob_tools::FileChange::Moved { from: "/w/a.txt".into(), to: "/elsewhere/b".into() }, ws);
        assert_eq!(c, FileChange::Moved { from: "a.txt".into(), to: "/elsewhere/b".into() });
    }

    #[test]
    fn cancel_while_waiting_denies() {
        let (_tx, rx) = channel();
        let cancel = AtomicBool::new(true);
        assert_eq!(wait_verdict(&rx, &cancel), Verdict::Deny("stopped".into()));
        let (tx, rx) = channel::<Verdict>();
        drop(tx);
        assert!(matches!(wait_verdict(&rx, &AtomicBool::new(false)), Verdict::Deny(_)));
    }
}
