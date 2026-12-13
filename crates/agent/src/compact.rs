//! Context compaction: when a chat's next request would pass a threshold of the context
//! window, the model first writes a dense summary of the conversation, and the request
//! continues from the system prompt + that summary + the newest turns verbatim.
//!
//! - Turns check before every model request (so also between tool rounds, when tool output
//!   balloons) and compact automatically; `ClientMsg::Compact` / `/compact [focus]` compact
//!   on demand.
//! - Every compaction is stored with the last message it covers, so after a restart the
//!   engine builds history from the latest compaction plus later messages ([`history`]).
//! - A summary that fails (server error, empty reply) never loses the turn: the request goes
//!   on uncompacted and [`byob_llm::budget::fit_history`] shortens it as before.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use byob_llm::{ChatMessage, StreamEvent, Usage, budget, toolprompt};
use byob_protocol::{Entry, EntryRole, StepStatus};

use crate::adapt::Plan;
use crate::attachments::Sent;

/// Opens the user message that carries a summary in the request transcript.
pub const SUMMARY_HEADER: &str = "[Summary of the earlier conversation, written when it was compacted to save context]";
/// The assistant's reply to the summary message (keeps roles alternating).
pub const SUMMARY_ACK: &str = "Understood. I have the context from the summary and will continue from there.";
/// Appended to the user's request when a compaction happens in the middle of a tool loop.
const RESUME_NOTE: &str = "[Note: the context was compacted while you were working on this request. The summary above says what you have done so far; \
continue from there without repeating finished steps.]";

/// At most this many automatic compactions in one turn (a summary that is itself too big
/// must not loop).
pub const MAX_PER_TURN: usize = 3;
/// Longest summary kept, in characters.
const MAX_SUMMARY_CHARS: usize = 40_000;
/// Stop reading the summary after this many bytes of text or of thinking.
const MAX_SUMMARY_BYTES: usize = 64 * 1024;
const MAX_REASONING_BYTES: usize = 128 * 1024;
/// Give up on a summary that takes longer than this.
const SUMMARY_TIMEOUT: Duration = Duration::from_secs(600);
/// Per-message caps when the conversation is written out for the summarizer (characters).
const USER_CHARS: usize = 8_000;
const ASSISTANT_CHARS: usize = 6_000;
const TOOL_CHARS: usize = 2_400;
const ARGS_CHARS: usize = 600;
/// Tokens left for the summarizer's instructions on top of the conversation.
const PROMPT_OVERHEAD: usize = 1_024;

pub(crate) const SYSTEM: &str = "You compress conversations between a user and an AI assistant (byob) that uses tools in a desktop harness. \
You write summaries the assistant will rely on to continue the work without the original messages, so precision matters more than style.";

const INSTRUCTIONS: &str = "Write a dense summary of the conversation above so the assistant can continue it without the original messages. \
Use these markdown sections, skipping empty ones:

## User goals
What the user wants overall and right now, in their words where it matters.
## Decisions and preferences
Choices made, constraints, what the user approved or rejected.
## Facts learned
Concrete findings: numbers, names, errors and their causes, answers given.
## Files and artifacts
Every file path and artifact id touched, and what was done to each.
## Important tool results
Key outputs, quoted briefly when exact values matter.
## Open tasks
What is unfinished or should happen next. If a request was in progress, say exactly where it stands.

Keep paths, ids, numbers, commands and names exactly as written. Don't invent anything. No preamble: start with the first heading. \
Aim for at most about 1200 words.";

/// When to compact. Settings and `--compact-at` fill it in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompactOptions {
    /// Compact automatically when a request would pass the threshold.
    pub auto: bool,
    /// Threshold in percent of the context window.
    pub threshold_percent: u8,
    /// Absolute threshold in tokens; overrides the percentage (testing).
    pub at_tokens: Option<usize>,
    /// Most recent turns kept verbatim by an automatic compaction before a request.
    pub keep_turns: usize,
}

impl Default for CompactOptions {
    fn default() -> Self {
        Self { auto: true, threshold_percent: 80, at_tokens: None, keep_turns: 2 }
    }
}

impl CompactOptions {
    /// Requests estimated above this many tokens are compacted first. Never more than the
    /// window minus the reply reserve (where `fit_history` would start cutting).
    pub fn threshold(&self, plan: &Plan) -> usize {
        let ceiling = plan.context.saturating_sub(plan.reserve).max(1);
        let percent = usize::from(self.threshold_percent.clamp(10, 95));
        self.at_tokens.unwrap_or_else(|| plan.context / 100 * percent).clamp(1, ceiling)
    }
}

/// `/compact` or `/compact <focus>`: `Some(focus)` (empty focus → `None`) if `text` is the command.
pub fn command(text: &str) -> Option<Option<String>> {
    let rest = text.trim().strip_prefix("/compact")?;
    if !rest.is_empty() && !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let focus = rest.trim();
    Some((!focus.is_empty()).then(|| focus.to_owned()))
}

/// The user/assistant pair that carries a summary in the request transcript.
pub fn summary_messages(summary: &str) -> [ChatMessage; 2] {
    [ChatMessage::user(format!("{SUMMARY_HEADER}\n\n{summary}")), ChatMessage::assistant(SUMMARY_ACK)]
}

fn is_summary(m: &ChatMessage) -> bool {
    m.role == "user" && m.content.as_deref().is_some_and(|c| c.starts_with(SUMMARY_HEADER))
}

/// Starts a turn: a user message that is neither a tool result nor a summary.
fn starts_turn(m: &ChatMessage) -> bool {
    m.role == "user" && !toolprompt::is_tool_result(m) && !is_summary(m)
}

/// Estimated tokens of `messages` that aren't an earlier summary pair: what a new summary
/// would actually condense.
pub fn fresh_tokens(messages: &[ChatMessage]) -> usize {
    messages
        .iter()
        .filter(|m| !is_summary(m) && !(m.role == "assistant" && m.content.as_deref() == Some(SUMMARY_ACK)))
        .map(budget::estimate_message_tokens)
        .fold(0, usize::saturating_add)
}

/// The request transcript built from a chat: the system prompt, the latest compaction's
/// summary, the finished entries after it, and the new user message (if any). A user message
/// is sent as the model first got it (`sent`, by entry: a `/command`'s expansion, a routine's
/// note), else as typed. Reasoning and tool steps are not sent back; failed or empty replies
/// are skipped, while a stopped one is sent as far as it got, with its tools listed and a
/// note: [`STOPPED_NOTE`] if the user stopped it, [`TIMED_OUT_NOTE`] if a routine's time
/// limit did. Roles always alternate. Also returns the entry id each message came from (0
/// for the system prompt, the summary pair, stand-ins and the new message).
pub fn history(
    entries: &[Entry],
    latest: Option<(u64, &str)>,
    sent: &BTreeMap<u64, Sent>,
    new_user: Option<&str>,
    system_prompt: &str,
) -> (Vec<ChatMessage>, Vec<u64>) {
    let mut out = vec![ChatMessage::system(system_prompt)];
    let mut ids = vec![0];
    let through = latest.map_or(0, |(t, _)| t);
    if let Some((_, summary)) = latest {
        out.extend(summary_messages(summary));
        ids.extend([0, 0]);
    }
    // A user message whose reply was skipped stands before the next one: a stand-in reply
    // between them keeps the roles alternating (some chat templates refuse two user
    // messages in a row, and the chat would fail from then on). The same for two replies
    // in a row (the message between them isn't kept, or a compaction covered it).
    let user = |out: &mut Vec<ChatMessage>, ids: &mut Vec<u64>, m: ChatMessage, id: u64| {
        if out.last().is_some_and(|m| m.role == "user") {
            out.push(ChatMessage::assistant(NO_REPLY));
            ids.push(0);
        }
        out.push(m);
        ids.push(id);
    };
    let assistant = |out: &mut Vec<ChatMessage>, ids: &mut Vec<u64>, text: String, id: u64| {
        if out.last().is_some_and(|m| m.role == "assistant") {
            out.push(ChatMessage::user(NO_MESSAGE));
            ids.push(0);
        }
        out.push(ChatMessage::assistant(text));
        ids.push(id);
    };
    for e in entries.iter().filter(|e| e.id > through && e.done) {
        // A reply that was stopped is sent as far as it got, saying why: the model must see
        // the next message as the user redirecting it (or a routine going on), not as the
        // aftermath of a failure.
        if e.role == EntryRole::Assistant
            && let Some(note) = stop_note(e.error.as_deref())
        {
            assistant(&mut out, &mut ids, stopped_reply(e, note), e.id);
            continue;
        }
        // A reply that wrote nothing but used tools (the part before the user steered it,
        // typically) lists them: skipped, the user's next message would follow a stand-in that
        // says it failed.
        // The same for one that wrote a little first ("I'll read them in order"): a part the
        // user steered ends without stats (the turn's stats go to its last part), and its text
        // alone wouldn't say what it had done (tool calls aren't sent back).
        let steered_part = e.stats.is_none() && !e.content.trim().is_empty();
        if e.role == EntryRole::Assistant && e.error.is_none() && (e.content.trim().is_empty() || steered_part) && !e.steps.is_empty() {
            let mut text = e.content.trim_end().to_owned();
            if !text.is_empty() {
                text.push_str("\n\n");
            }
            text.push_str(&tool_list(e, TOOLS_USED));
            if e.undone {
                text = format!("{text}\n\n{UNDONE_NOTE}");
            }
            assistant(&mut out, &mut ids, text, e.id);
            continue;
        }
        if e.error.is_some() || (e.content.is_empty() && e.attachments.is_empty()) {
            continue;
        }
        match e.role {
            EntryRole::User => {
                let text = sent.get(&e.id).and_then(|s| s.text.as_deref()).unwrap_or(&e.content);
                user(&mut out, &mut ids, ChatMessage::user(crate::attachments::with_names(text, &e.attachments)), e.id);
            }
            // A reply whose file changes the user undid says so: the files aren't as it says.
            EntryRole::Assistant if e.undone => assistant(&mut out, &mut ids, format!("{}\n\n{UNDONE_NOTE}", e.content.trim_end()), e.id),
            EntryRole::Assistant => assistant(&mut out, &mut ids, e.content.clone(), e.id),
        }
    }
    if let Some(text) = new_user {
        user(&mut out, &mut ids, ChatMessage::user(text), 0);
    }
    (out, ids)
}

/// Heads the tools a reply part ran before the user's next message (see [`history`]). Said
/// as byob's record: a model reading a plain list in its own reply took it for something it
/// had only claimed, and said it had read nothing.
pub const TOOLS_USED: &str = "(byob's record, not written by you: you ran these tools here, before the user's next message. Their results aren't repeated.)";

/// After a reply the user undid (see [`history`]).
pub const UNDONE_NOTE: &str = "(The user undid this reply's file changes: the files are back as they were before it.)";

/// The stand-in for a reply that failed or came back empty (see [`history`]).
pub const NO_REPLY: &str = "(No reply: it failed or came back empty.)";

/// Stands between two replies in a row (see [`history`]).
pub const NO_MESSAGE: &str = "(No message here: what the user sent before the next reply isn't kept.)";

/// Ends a reply the user stopped (see [`history`]).
pub const STOPPED_NOTE: &str = "(The user stopped this reply here, before it finished. It didn't fail: go by the user's next message.)";

/// Ends a routine's reply that its time limit stopped (see [`history`]).
pub const TIMED_OUT_NOTE: &str = "(byob stopped this reply here, before it finished: it was still going after an hour, the most a routine's run may take. \
The user didn't stop it.)";

/// The note a reply that ended with `error` is sent with, if it was stopped rather than failed.
fn stop_note(error: Option<&str>) -> Option<&'static str> {
    match error? {
        crate::turn::STOPPED => Some(STOPPED_NOTE),
        crate::routines::RAN_TOO_LONG => Some(TIMED_OUT_NOTE),
        _ => None,
    }
}

/// Most tool steps a stopped reply lists.
const STOPPED_STEPS: usize = 30;
/// Longest step title a stopped reply lists (characters, on one line).
const STOPPED_TITLE_CHARS: usize = 120;

/// A stopped reply as the model reads it: what it wrote, the tools it had used (their effects
/// stay, though the text may not say so yet), that its file changes were undone if they
/// were, and `note`.
fn stopped_reply(e: &Entry, note: &str) -> String {
    let mut out = e.content.trim_end().to_owned();
    if !e.steps.is_empty() {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(&tool_list(e, "(Tools used before the stop:)"));
    }
    if e.undone {
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str(UNDONE_NOTE);
    }
    if !out.is_empty() {
        out.push_str("\n\n");
    }
    out.push_str(note);
    out
}

/// `heading`, then a line per tool step of `e` (at most [`STOPPED_STEPS`]).
fn tool_list(e: &Entry, heading: &str) -> String {
    let mut out = heading.to_owned();
    for s in e.steps.iter().take(STOPPED_STEPS) {
        let title = crate::limits::one_line(&s.title, STOPPED_TITLE_CHARS);
        let _ = match s.status {
            StepStatus::Done => write!(out, "\n- {title}"),
            // An approval the stop answered: Denied while byob runs, Failed once read back
            // from the store; the same either way.
            _ if s.detail == crate::turn::STOPPED => write!(out, "\n- {title} (not run: stopped)"),
            StepStatus::Denied => write!(out, "\n- {title} (not allowed)"),
            _ => write!(out, "\n- {title} (failed or cut off)"),
        };
    }
    if e.steps.len() > STOPPED_STEPS {
        let _ = write!(out, "\n- … and {} more", e.steps.len().saturating_sub(STOPPED_STEPS));
    }
    out
}

/// Index of the first message that isn't a system prompt.
pub fn content_start(messages: &[ChatMessage]) -> usize {
    messages.iter().position(|m| m.role != "system").unwrap_or(messages.len())
}

/// Where the verbatim tail starts when compacting before a request: the newest `keep` turns
/// before `end` (the new user message) that fit in `room` tokens together. `None` if that
/// leaves nothing worth summarizing (only an earlier summary, or nothing at all).
pub fn split_point(messages: &[ChatMessage], end: usize, keep: usize, room: usize) -> Option<usize> {
    let start = content_start(messages);
    let end = end.min(messages.len());
    let mut split = end;
    let mut kept = 0usize;
    let mut cost = 0usize;
    for i in (start..end).rev() {
        let Some(m) = messages.get(i) else { break };
        cost = cost.saturating_add(budget::estimate_message_tokens(m));
        if cost > room {
            break;
        }
        if starts_turn(m) {
            if kept == keep {
                break;
            }
            kept += 1;
            split = i;
        }
    }
    let old_summary = messages.get(start).is_some_and(is_summary);
    let first_new = if old_summary { start.saturating_add(2) } else { start };
    (split > first_new).then_some(split)
}

/// Compacting in the middle of a tool loop: everything is summarized and the turn goes on
/// from the summary and a copy of the user's request (with a note).
pub fn resume_message(messages: &[ChatMessage]) -> Option<ChatMessage> {
    let mut m = messages.iter().rev().find(|m| starts_turn(m))?.clone();
    let text = m.content.take().unwrap_or_default();
    m.content = Some(format!("{text}\n\n{RESUME_NOTE}"));
    Some(m)
}

/// A summary the model wrote.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub text: String,
    pub usage: Option<Usage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Failure {
    /// The user stopped it.
    Stopped,
    Error(String),
}

/// Another model that writes the summaries (the `utility` model role), with its plan.
#[derive(Debug, Clone)]
pub struct Helper {
    pub llm: byob_llm::Client,
    pub plan: Plan,
}

/// [`summarize`] by the `utility` model when there is one, else (or if it fails) by the
/// chat's own `llm`. A stop isn't a failure: it isn't tried again.
pub fn summarize_via(
    utility: Option<&Helper>,
    llm: &byob_llm::Client,
    messages: &[ChatMessage],
    focus: Option<&str>,
    plan: &Plan,
    session: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Summary, Failure> {
    if let Some(h) = utility {
        let u_session = (h.plan.key == plan.key).then_some(session).flatten();
        match summarize(&h.llm, messages, focus, &h.plan, u_session, cancel) {
            Err(Failure::Error(e)) => log::warn!("the utility model couldn't summarize ({e}); the chat's model tries"),
            done => return done,
        }
    }
    summarize(llm, messages, focus, plan, session, cancel)
}

/// Ask the model for a summary of `messages` (the system prompt is left out). Not streamed
/// to anyone; bounded in size and time. `focus` is what the user wants kept in detail.
pub fn summarize(
    llm: &byob_llm::Client,
    messages: &[ChatMessage],
    focus: Option<&str>,
    plan: &Plan,
    session: Option<&str>,
    cancel: &AtomicBool,
) -> Result<Summary, Failure> {
    let room = plan.context.saturating_sub(plan.reserve).saturating_sub(PROMPT_OVERHEAD).max(256);
    let request = request(messages, focus, room);
    let stop = AtomicBool::new(false);
    let started = Instant::now();
    let (mut content, mut reasoning) = (0usize, 0usize);
    let mut overthought = false;
    let hint = byob_llm::StreamHint { slot: None, session, ..Default::default() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let until = byob_llm::StopWhen { cancel, also: Some(&stop), deadline: started.checked_add(SUMMARY_TIMEOUT) };
        llm.stream_chat_with_hint_until(&request, &[], hint, until, |ev| {
            match ev {
                StreamEvent::Content(t) => content = content.saturating_add(t.len()),
                StreamEvent::Reasoning(t) => reasoning = reasoning.saturating_add(t.len()),
            }
            overthought |= reasoning > MAX_REASONING_BYTES && content == 0;
            if cancel.load(Ordering::Relaxed) || content > MAX_SUMMARY_BYTES || overthought || started.elapsed() > SUMMARY_TIMEOUT {
                stop.store(true, Ordering::Relaxed);
            }
        })
    }));
    if cancel.load(Ordering::Relaxed) {
        return Err(Failure::Stopped);
    }
    let out = match result {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(Failure::Error(e.to_string())),
        Err(_) => return Err(Failure::Error("internal error while summarizing".into())),
    };
    if overthought {
        return Err(Failure::Error("the model kept thinking instead of writing the summary".into()));
    }
    let text = clean(&out.content);
    if text.is_empty() {
        return Err(Failure::Error("the model returned an empty summary".into()));
    }
    Ok(Summary { text, usage: out.usage })
}

/// The summarizer's request: instructions, and the conversation written out as text (so it
/// works the same in every tool-calling mode) within `room` tokens.
pub fn request(messages: &[ChatMessage], focus: Option<&str>, room: usize) -> Vec<ChatMessage> {
    let mut ask = format!("<conversation>\n{}\n</conversation>\n\n{INSTRUCTIONS}", render(messages, room));
    if let Some(f) = focus.map(str::trim).filter(|f| !f.is_empty()) {
        ask.push_str(&format!("\n\nThe user asked this summary to focus on: {}. Keep everything relevant to that in full detail.", clip(f, 1_000)));
    }
    vec![ChatMessage::system(SYSTEM), ChatMessage::user(ask)]
}

/// The conversation as plain text blocks within `room` estimated tokens: long messages keep
/// their head and tail; if that is still too much, the oldest blocks go (an earlier summary
/// at the start is kept).
pub fn render(messages: &[ChatMessage], room: usize) -> String {
    let mut names = std::collections::BTreeMap::new();
    let mut blocks: Vec<String> = Vec::new();
    for m in messages.iter().filter(|m| m.role != "system") {
        let text = m.content.as_deref().unwrap_or_default();
        let images = if m.images.is_empty() { String::new() } else { format!("\n[{} image(s) attached]", m.images.len()) };
        let block = match m.role.as_str() {
            "user" if is_summary(m) => format!("### Summary of what came before\n{}", text.strip_prefix(SUMMARY_HEADER).unwrap_or(text).trim()),
            "user" if toolprompt::is_tool_result(m) => format!("### Tool result\n{}", clip(text, TOOL_CHARS)),
            "user" => format!("### User\n{}{images}", clip(text, USER_CHARS)),
            "assistant" if text == SUMMARY_ACK => continue,
            "assistant" => {
                let mut b = String::from("### Assistant");
                if !text.trim().is_empty() {
                    b.push('\n');
                    b.push_str(&clip(text, ASSISTANT_CHARS));
                }
                for c in &m.tool_calls {
                    names.insert(c.id.clone(), c.function.name.clone());
                    b.push_str(&format!("\n→ called `{}` with {}", c.function.name, clip(&c.function.arguments, ARGS_CHARS)));
                }
                b
            }
            "tool" => {
                let name = m.tool_call_id.as_ref().and_then(|id| names.get(id)).map_or("tool", String::as_str);
                format!("### Result of `{name}`\n{}", clip(text, TOOL_CHARS))
            }
            other => format!("### {other}\n{}", clip(text, TOOL_CHARS)),
        };
        blocks.push(block);
    }
    let costs: Vec<usize> = blocks.iter().map(|b| budget::estimate_tokens(b).saturating_add(2)).collect();
    let total = costs.iter().copied().fold(0, usize::saturating_add);
    if total <= room {
        return blocks.join("\n\n");
    }
    // Keep a leading summary, then as many of the newest blocks as fit.
    let lead = usize::from(blocks.first().is_some_and(|b| b.starts_with("### Summary")));
    let mut used = costs.iter().take(lead).copied().fold(0, usize::saturating_add);
    let mut from = blocks.len();
    for i in (lead..blocks.len()).rev() {
        let c = costs.get(i).copied().unwrap_or(0);
        if used.saturating_add(c) > room && from < blocks.len() {
            break;
        }
        used = used.saturating_add(c);
        from = i;
    }
    let mut out: Vec<String> = blocks.iter().take(lead).cloned().collect();
    if from > lead {
        out.push(format!("[… {} earlier messages left out to fit …]", from - lead));
    }
    out.extend(blocks.into_iter().skip(from));
    let text = out.join("\n\n");
    // A single block can still be too big (a huge summary or message): keep head and tail.
    clip(&text, room.saturating_mul(3))
}

/// At most `max` characters: the head and the tail, with a marker between.
fn clip(text: &str, max: usize) -> String {
    let n = text.chars().count();
    if n <= max {
        return text.to_owned();
    }
    let head = max.saturating_mul(2) / 3;
    let tail = max.saturating_sub(head);
    let mut out: String = text.chars().take(head).collect();
    out.push_str(&format!("\n[… {} characters left out …]\n", n.saturating_sub(head + tail)));
    out.extend(text.chars().skip(n.saturating_sub(tail)));
    out
}

/// Tidy the model's summary: trimmed, a wrapping code fence removed, bounded.
fn clean(raw: &str) -> String {
    let mut t = raw.trim();
    if let Some(inner) = t.strip_prefix("```markdown").or_else(|| t.strip_prefix("```md")).or_else(|| t.strip_prefix("```")) {
        t = inner.strip_suffix("```").unwrap_or(inner).trim();
    }
    if t.chars().count() <= MAX_SUMMARY_CHARS {
        return t.to_owned();
    }
    let mut out: String = t.chars().take(MAX_SUMMARY_CHARS).collect();
    out.push_str("\n…");
    out
}

/// Token use of one chat, kept by the engine for the header meter.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub model_calls: u64,
    pub compactions: u64,
    pub elapsed_ms: u64,
    pub last_prompt: u64,
    pub last_completion: u64,
    /// What the context holds now and whether that is an estimate; `None` until a request
    /// ran (the engine estimates the next request then).
    pub context: Option<(u64, bool)>,
    pub compacting: bool,
    /// Subagents' token use and requests (kept apart from the chat's own).
    pub agent_prompt: u64,
    pub agent_completion: u64,
    pub agent_calls: u64,
    /// Live `wv-serve` engine telemetry for this chat.
    pub engine: Option<byob_protocol::EngineMetrics>,
}

impl Tally {
    /// From what the store remembers: replies' stats and manual compactions (automatic ones
    /// are counted in their reply's stats).
    pub fn from_store(messages: &[byob_store::StoredMessage], compactions: &[byob_store::Compaction]) -> Self {
        let mut t = Self::default();
        for s in messages.iter().filter_map(|m| m.stats.as_ref()) {
            t.prompt_tokens = t.prompt_tokens.saturating_add(s.prompt_tokens);
            t.completion_tokens = t.completion_tokens.saturating_add(s.completion_tokens);
            t.elapsed_ms = t.elapsed_ms.saturating_add(s.elapsed_ms);
            // Rows from before calls were counted made at least one.
            t.model_calls = t.model_calls.saturating_add(s.model_calls.max(1));
        }
        for c in compactions {
            t.compactions = t.compactions.saturating_add(1);
            if c.manual {
                t.prompt_tokens = t.prompt_tokens.saturating_add(c.prompt_tokens);
                t.completion_tokens = t.completion_tokens.saturating_add(c.completion_tokens);
                t.model_calls = t.model_calls.saturating_add(1);
            }
        }
        t
    }

    /// Add what stored subagent runs used.
    pub fn add_runs(&mut self, runs: &[byob_store::AgentRun]) {
        for s in runs.iter().filter_map(|r| r.stats.as_ref()) {
            self.agent_prompt = self.agent_prompt.saturating_add(s.prompt_tokens);
            self.agent_completion = self.agent_completion.saturating_add(s.completion_tokens);
            self.agent_calls = self.agent_calls.saturating_add(s.model_calls);
        }
    }

    /// One subagent model request finished.
    pub fn agent_call(&mut self, prompt: u64, completion: u64) {
        self.agent_prompt = self.agent_prompt.saturating_add(prompt);
        self.agent_completion = self.agent_completion.saturating_add(completion);
        self.agent_calls = self.agent_calls.saturating_add(1);
    }

    /// One model request finished.
    pub fn call(&mut self, prompt: u64, completion: u64) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(prompt);
        self.completion_tokens = self.completion_tokens.saturating_add(completion);
        self.model_calls = self.model_calls.saturating_add(1);
        self.last_prompt = prompt;
        self.last_completion = completion;
    }

    /// A helper model request of a reply finished (the reviewer's): counted with the chat's
    /// use, but it isn't the chat's latest request.
    pub fn helper_call(&mut self, prompt: u64, completion: u64) {
        self.prompt_tokens = self.prompt_tokens.saturating_add(prompt);
        self.completion_tokens = self.completion_tokens.saturating_add(completion);
        self.model_calls = self.model_calls.saturating_add(1);
    }

    /// Fold one model call's live `wv-serve` metrics sample into the chat's running summary.
    pub fn merge_engine(&mut self, sample: byob_protocol::EngineMetrics) {
        let cur = self.engine.get_or_insert_with(byob_protocol::EngineMetrics::default);
        if sample.last_decode_tps_x10 > 0 {
            cur.last_decode_tps_x10 = sample.last_decode_tps_x10;
            cur.peak_decode_tps_x10 = cur.peak_decode_tps_x10.max(sample.last_decode_tps_x10);
        }
        if sample.last_prefill_tps > 0 {
            cur.last_prefill_tps = sample.last_prefill_tps;
        }
        if sample.last_ttft_ms > 0 {
            cur.last_ttft_ms = sample.last_ttft_ms;
        }
        if sample.last_al_x100 > 0 {
            cur.last_al_x100 = sample.last_al_x100;
        }
        cur.last_prefix_hit = sample.last_prefix_hit;
        cur.psam_flips = cur.psam_flips.saturating_add(sample.psam_flips);
        cur.prefix_cache_hits = cur.prefix_cache_hits.saturating_add(sample.prefix_cache_hits);
        cur.sam_seeds = sample.sam_seeds;
        cur.sam_seeded_tokens = sample.sam_seeded_tokens;
    }
}

/// The compaction hook's id (bundled plugin `compaction`, `hooks[].native`).
pub const HOOK: &str = "compaction";
/// Where it runs among `before_request` hooks when no plugin names it.
pub const HOOK_PRIORITY: i64 = 100;

/// Automatic compaction as a `before_request` hook (see the module docs).
pub(crate) struct CompactionHook;

/// What the hook remembers during one turn.
#[derive(Default)]
struct TurnState {
    /// Compactions made, and whether one failed (then this turn stops trying).
    compactions: usize,
    failed: bool,
    /// Estimated request tokens right after this turn's last compaction.
    compacted_to: usize,
}

impl crate::hooks::NativeHook for CompactionHook {
    /// Before a model request: if it would pass the threshold, summarize the conversation
    /// and continue from the summary. Before the first request the newest turns stay
    /// verbatim; later (inside the tool loop) everything is summarized and the request is
    /// repeated after the summary. A failed summary leaves the messages alone (fit_history
    /// still shortens them) and turns compaction off for the rest of the turn.
    fn before_request(&self, ctx: &mut crate::hooks::RequestCtx<'_>) -> crate::hooks::Flow {
        use crate::hooks::Flow;
        use crate::turn::{Compacted, TurnEvent};
        let Some(auto) = ctx.compact else { return Flow::Continue };
        let slot = ctx.state.entry(HOOK.to_owned()).or_insert_with(|| Box::new(TurnState::default()));
        let Some(st) = slot.downcast_mut::<TurnState>() else { return Flow::Continue };
        if st.failed || st.compactions >= MAX_PER_TURN {
            return Flow::Continue;
        }
        let before = ctx.plan.raw_tokens(ctx.messages, ctx.specs);
        // After a compaction in this turn, wait until the request has grown again by a
        // quarter of the threshold (a threshold just above the fixed prompt would churn).
        if before <= auto.at || before < st.compacted_to.saturating_add(auto.at / 4) {
            return Flow::Continue;
        }
        let start = content_start(ctx.messages);
        let (covered, tail, through) = if ctx.round == 0 {
            let end = ctx.messages.len().saturating_sub(1);
            let Some(split) = split_point(ctx.messages, end, auto.keep_turns, auto.at / 4) else { return Flow::Continue };
            let through = ctx.ids.get(..split).and_then(|ids| ids.iter().rev().find(|id| **id > 0)).copied().unwrap_or(0);
            (ctx.messages.get(start..split).unwrap_or_default().to_vec(), ctx.messages.get(split..).unwrap_or_default().to_vec(), through)
        } else {
            let Some(resume) = resume_message(ctx.messages) else { return Flow::Continue };
            (ctx.messages.get(start..).unwrap_or_default().to_vec(), vec![resume], ctx.prior)
        };
        // Not worth a model call if little but an earlier summary would be summarized (the
        // threshold may sit just above the system prompt and tool definitions).
        if fresh_tokens(&covered) < auto.at / 4 {
            return Flow::Continue;
        }
        log::info!("compacting the context of entry {} (~{before} tokens, threshold {})", ctx.entry, auto.at);
        let id = ctx.entry;
        (ctx.emit)(TurnEvent::Compacting { id, on: true });
        let session = (ctx.plan.sam && !ctx.child).then_some(ctx.chat);
        let result = summarize_via(auto.utility.as_ref(), ctx.llm, &covered, None, ctx.plan, session, ctx.cancel);
        (ctx.emit)(TurnEvent::Compacting { id, on: false });
        let summary = match result {
            Ok(s) => s,
            Err(Failure::Stopped) => return Flow::Stop("stopped".into()),
            Err(Failure::Error(e)) => {
                log::warn!("compaction failed: {e}");
                st.failed = true;
                let text = format!("Couldn't summarize the conversation to free context ({e}); older messages were shortened instead.");
                (ctx.emit)(TurnEvent::Notice { id, text });
                return Flow::Continue;
            }
        };
        *ctx.model_calls = ctx.model_calls.saturating_add(1);
        st.compactions = st.compactions.saturating_add(1);
        let (prompt, completion) = summary.usage.map_or((0, 0), |u| (u.prompt_tokens, u.completion_tokens));
        ctx.usage.prompt_tokens = ctx.usage.prompt_tokens.saturating_add(prompt);
        ctx.usage.completion_tokens = ctx.usage.completion_tokens.saturating_add(completion);
        let mut messages: Vec<ChatMessage> = ctx.messages.get(..start).unwrap_or_default().to_vec();
        messages.extend(summary_messages(&summary.text));
        messages.extend(tail);
        let after = ctx.plan.raw_tokens(&messages, ctx.specs);
        let to_u64 = |n: usize| u64::try_from(n).unwrap_or(u64::MAX);
        if after >= before {
            // A summary longer than what it replaces: keep the messages, stop trying.
            st.failed = true;
            (ctx.emit)(TurnEvent::Usage { id, prompt, completion, context: to_u64(before), estimated: true, engine: None });
            let text = "The conversation summary came out longer than the conversation; older messages were shortened instead.".to_owned();
            (ctx.emit)(TurnEvent::Notice { id, text });
            return Flow::Continue;
        }
        *ctx.messages = messages;
        st.compacted_to = after;
        (ctx.emit)(TurnEvent::Usage { id, prompt, completion, context: to_u64(after), estimated: true, engine: None });
        let made = Compacted {
            through,
            summary: summary.text,
            tokens_before: to_u64(before),
            tokens_after: to_u64(after),
            prompt_tokens: prompt,
            completion_tokens: completion,
        };
        (ctx.emit)(TurnEvent::Compacted { id, made });
        Flow::Continue
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_llm::ToolCall;

    fn plan(context: usize) -> Plan {
        Plan {
            key: String::new(),
            prompt_tools: false,
            fallback: false,
            context,
            reserve: budget::default_reply_reserve(context),
            vision: None,
            image_quality: 0,
            slots: None,
            sam: false,
            greedy_tool_calls: None,
        }
    }

    #[test]
    fn threshold_follows_window_and_override() {
        let o = CompactOptions::default();
        assert_eq!(o.threshold(&plan(262_144)), 262_144 / 100 * 80);
        // Never above where fit_history starts cutting.
        assert_eq!(CompactOptions { threshold_percent: 95, ..o }.threshold(&plan(8192)), 8192 - 1024);
        assert_eq!(CompactOptions { at_tokens: Some(3000), ..o }.threshold(&plan(262_144)), 3000);
        assert_eq!(CompactOptions { at_tokens: Some(0), ..o }.threshold(&plan(262_144)), 1);
        assert_eq!(CompactOptions { threshold_percent: 0, ..o }.threshold(&plan(10_000)), 1000);
    }

    #[test]
    fn compact_command_is_recognized() {
        assert_eq!(command("/compact"), Some(None));
        assert_eq!(command("  /compact   keep the CSV analysis details "), Some(Some("keep the CSV analysis details".into())));
        assert_eq!(command("/compactly"), None);
        assert_eq!(command("please /compact"), None);
    }

    fn entry(id: u64, role: EntryRole, text: &str) -> Entry {
        Entry {
            id,
            role,
            content: text.into(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats: None,
            steps: vec![],
            undoable: false,
            undone: false,
            attachments: vec![],
        }
    }

    #[test]
    fn history_starts_after_the_latest_compaction() {
        let entries =
            vec![entry(1, EntryRole::User, "a"), entry(2, EntryRole::Assistant, "b"), entry(3, EntryRole::User, "c"), entry(4, EntryRole::Assistant, "d")];
        let (h, ids) = history(&entries, None, &BTreeMap::new(), Some("e"), "sys");
        assert_eq!(h.len(), 6);
        assert_eq!(ids, [0, 1, 2, 3, 4, 0]);
        let (h, ids) = history(&entries, Some((2, "they said a, b")), &BTreeMap::new(), Some("e"), "sys");
        let texts: Vec<_> = h.iter().map(|m| m.content.clone().unwrap()).collect();
        assert!(texts[1].starts_with(SUMMARY_HEADER) && texts[1].ends_with("they said a, b"));
        assert_eq!(&texts[2..], [SUMMARY_ACK, "c", "d", "e"]);
        assert_eq!(ids, [0, 0, 0, 3, 4, 0]);
    }

    #[test]
    fn a_stopped_reply_is_sent_as_stopped_and_a_failed_one_is_skipped() {
        let mut stopped = entry(2, EntryRole::Assistant, "Looking at ");
        stopped.error = Some(crate::turn::STOPPED.into());
        let step = |title: &str, status| byob_protocol::Step {
            id: 1,
            tool: "t".into(),
            title: title.into(),
            access: byob_protocol::ToolAccess::Read,
            status,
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
        stopped.steps = vec![step("Read notes.md", StepStatus::Done), step("Ran `make`", StepStatus::Failed)];
        // Stopped before it wrote or did anything: still there, still saying so.
        let mut silent = entry(4, EntryRole::Assistant, "");
        silent.error = Some(crate::turn::STOPPED.into());
        let mut failed = entry(6, EntryRole::Assistant, "half");
        failed.error = Some("server error".into());
        let entries = vec![
            entry(1, EntryRole::User, "a"),
            stopped,
            entry(3, EntryRole::User, "no, b"),
            silent,
            entry(5, EntryRole::User, "c"),
            failed,
            entry(7, EntryRole::User, "d"),
        ];
        let (h, ids) = history(&entries, None, &BTreeMap::new(), None, "sys");
        let texts: Vec<_> = h.iter().map(|m| m.content.clone().unwrap()).collect();
        assert_eq!(texts[2], format!("Looking at\n\n(Tools used before the stop:)\n- Read notes.md\n- Ran `make` (failed or cut off)\n\n{STOPPED_NOTE}"));
        assert_eq!(&texts[3..], ["no, b", STOPPED_NOTE, "c", NO_REPLY, "d"]);
        assert_eq!(ids, [0, 1, 2, 3, 4, 5, 0, 7]);
    }

    /// A reply that only ran tools (the part of a reply before the user steered it) lists
    /// them, so the user's message after it doesn't follow "(No reply: it failed …)".
    #[test]
    fn a_reply_that_only_used_tools_lists_them() {
        let mut part = entry(2, EntryRole::Assistant, "");
        part.steps = vec![step("Read notes.md", StepStatus::Done, "")];
        let entries = vec![entry(1, EntryRole::User, "a"), part, entry(3, EntryRole::User, "not that one"), entry(4, EntryRole::Assistant, "ok")];
        let (h, ids) = history(&entries, None, &BTreeMap::new(), Some("next"), "sys");
        assert!(roles_alternate(&h), "{:?}", texts(&h));
        let part = format!("{TOOLS_USED}\n- Read notes.md");
        assert_eq!(texts(&h)[1..], ["a", part.as_str(), "not that one", "ok", "next"]);
        assert_eq!(ids, [0, 1, 2, 3, 4, 0]);
    }

    fn step(title: &str, status: StepStatus, detail: &str) -> byob_protocol::Step {
        byob_protocol::Step {
            id: 1,
            tool: "t".into(),
            title: title.into(),
            access: byob_protocol::ToolAccess::Read,
            status,
            detail: detail.into(),
            changes: vec![],
            at: 0,
            media: vec![],
            preview: None,
            artifacts: vec![],
            delegation: None,
            ask: None,
            views: vec![],
            review: None,
        }
    }

    fn texts(h: &[ChatMessage]) -> Vec<String> {
        h.iter().map(|m| m.content.clone().unwrap_or_default()).collect()
    }

    fn roles_alternate(h: &[ChatMessage]) -> bool {
        h.windows(2).all(|w| w[0].role != w[1].role)
    }

    /// Regression: the stopped branch pushed its reply without checking the role before it,
    /// so two assistant messages came in a row (strict chat templates refuse that on every
    /// later turn): after a compaction saved through the user message before a stopped reply
    /// (as compactions before stopped replies were sent could be), and around a user message
    /// that isn't kept (an image-only message saved before attachments were).
    #[test]
    fn roles_alternate_around_stopped_replies_and_missing_messages() {
        let mut stopped = entry(2, EntryRole::Assistant, "Looking");
        stopped.error = Some(crate::turn::STOPPED.into());
        let entries = vec![entry(1, EntryRole::User, "a"), stopped.clone(), entry(3, EntryRole::User, "b"), entry(4, EntryRole::Assistant, "c")];
        let (h, ids) = history(&entries, Some((1, "they asked a")), &BTreeMap::new(), Some("d"), "sys");
        assert!(roles_alternate(&h), "{:?}", texts(&h));
        assert_eq!(texts(&h)[2..5], [SUMMARY_ACK.to_owned(), NO_MESSAGE.to_owned(), format!("Looking\n\n{STOPPED_NOTE}")]);
        assert_eq!(ids, [0, 0, 0, 0, 2, 3, 4, 0]);
        // An image-only message from before attachments were kept: nothing to send.
        let entries =
            vec![entry(1, EntryRole::User, "a"), entry(2, EntryRole::Assistant, "b"), entry(3, EntryRole::User, ""), entry(4, EntryRole::Assistant, "c")];
        let (h, _) = history(&entries, None, &BTreeMap::new(), Some("d"), "sys");
        assert!(roles_alternate(&h), "{:?}", texts(&h));
        assert_eq!(texts(&h)[1..], ["a", "b", NO_MESSAGE, "c", "d"]);
        let mut entries = entries;
        entries[3] = stopped;
        entries[3].id = 4;
        let (h, _) = history(&entries, None, &BTreeMap::new(), None, "sys");
        assert!(roles_alternate(&h), "{:?}", texts(&h));
    }

    /// Regression: a stopped reply whose file changes the user undid didn't say so (the
    /// stopped branch came before the undone one), so the model took its edits as standing.
    #[test]
    fn a_stopped_reply_that_was_undone_says_so() {
        let mut stopped = entry(2, EntryRole::Assistant, "Editing");
        stopped.error = Some(crate::turn::STOPPED.into());
        stopped.undone = true;
        stopped.steps = vec![step("Wrote a.md", StepStatus::Done, "")];
        let (h, _) = history(&[entry(1, EntryRole::User, "a"), stopped], None, &BTreeMap::new(), Some("try another way"), "sys");
        assert_eq!(texts(&h)[2], format!("Editing\n\n(Tools used before the stop:)\n- Wrote a.md\n\n{UNDONE_NOTE}\n\n{STOPPED_NOTE}"));
    }

    /// Regression: an approval the stop answered read as "not allowed" (as if the user had
    /// refused it), and as "failed or cut off" once read back from the store, so the request
    /// changed across a restart. It reads as not run because of the stop, both ways. Titles
    /// (not capped in the store) are listed on one line, capped.
    #[test]
    fn a_step_the_stop_answered_reads_the_same_before_and_after_a_restart() {
        let reply = |status| {
            let mut e = entry(2, EntryRole::Assistant, "");
            e.error = Some(crate::turn::STOPPED.into());
            e.steps = vec![step("Write a.md", status, crate::turn::STOPPED), step(&format!("Ran\n{}", "x".repeat(5_000)), StepStatus::Done, "")];
            e
        };
        let live = stopped_reply(&reply(StepStatus::Denied), STOPPED_NOTE);
        let reloaded = stopped_reply(&reply(StepStatus::Failed), STOPPED_NOTE);
        assert_eq!(live, reloaded);
        assert!(live.contains("- Write a.md (not run: stopped)"), "{live}");
        let ran = live.lines().find(|l| l.starts_with("- Ran")).unwrap();
        assert!(ran.chars().count() <= STOPPED_TITLE_CHARS + 2, "{}", ran.len());
    }

    /// A routine's reply its time limit stopped isn't said to be the user's stop.
    #[test]
    fn a_reply_the_time_limit_stopped_isnt_the_users_stop() {
        let mut timed_out = entry(2, EntryRole::Assistant, "Still looking");
        timed_out.error = Some(crate::routines::RAN_TOO_LONG.into());
        let (h, _) = history(&[entry(1, EntryRole::User, "a"), timed_out], None, &BTreeMap::new(), Some("and?"), "sys");
        assert_eq!(texts(&h)[2], format!("Still looking\n\n{TIMED_OUT_NOTE}"));
        assert!(!texts(&h)[2].contains("user stopped"));
    }

    /// A user message goes again as the model first got it (a `/command`'s expansion), not
    /// as typed.
    #[test]
    fn earlier_messages_go_as_first_sent() {
        let entries = vec![entry(1, EntryRole::User, "/haiku sea"), entry(2, EntryRole::Assistant, "Waves...")];
        let sent = BTreeMap::from([(1, Sent { text: Some("Write a haiku about: sea".into()), previews: BTreeMap::new() })]);
        let (h, _) = history(&entries, None, &sent, Some("again"), "sys");
        assert_eq!(texts(&h)[1..], ["Write a haiku about: sea", "Waves...", "again"]);
    }

    #[test]
    fn split_keeps_the_newest_turns_that_fit() {
        let mut h = vec![ChatMessage::system("sys")];
        for i in 0..4 {
            h.push(ChatMessage::user(format!("q{i}")));
            h.push(ChatMessage::assistant(format!("a{i}")));
        }
        h.push(ChatMessage::user("new"));
        let end = h.len() - 1;
        assert_eq!(split_point(&h, end, 2, 10_000), Some(5), "q2 onwards kept");
        assert_eq!(split_point(&h, end, 0, 10_000), Some(end), "everything before the new message summarized");
        // A tiny room keeps no turn.
        assert_eq!(split_point(&h, end, 2, 1), Some(end));
        // Keeping more turns than there are leaves nothing to summarize.
        assert_eq!(split_point(&h, end, 9, 10_000), None);
        // Only an earlier summary before the kept turns: nothing new to summarize.
        let mut s = vec![ChatMessage::system("sys")];
        s.extend(summary_messages("old"));
        s.extend([ChatMessage::user("q"), ChatMessage::assistant("a"), ChatMessage::user("new")]);
        assert_eq!(split_point(&s, 5, 1, 10_000), None);
        assert_eq!(split_point(&s, 5, 0, 10_000), Some(5));
    }

    #[test]
    fn render_writes_tools_and_fits_the_room() {
        let call = ToolCall { id: "c1".into(), name: "read_file".into(), arguments: r#"{"path":"data.csv"}"#.into() };
        let mut h = vec![ChatMessage::system("sys")];
        h.extend(summary_messages("earlier: the user likes CSV"));
        h.push(ChatMessage::user("read data.csv"));
        h.push(ChatMessage::assistant_tool_calls(None, std::slice::from_ref(&call)));
        h.push(ChatMessage::tool_result("c1", format!("HEAD {} TAIL", "x".repeat(20_000))));
        h.push(ChatMessage::assistant("It has 3 rows."));
        let text = render(&h, 100_000);
        assert!(text.starts_with("### Summary of what came before\nearlier: the user likes CSV"), "{text}");
        assert!(!text.contains(SUMMARY_ACK) && !text.contains("sys"));
        assert!(text.contains("→ called `read_file` with {\"path\":\"data.csv\"}"));
        assert!(text.contains("### Result of `read_file`\nHEAD") && text.contains("TAIL") && text.contains("characters left out"));
        // Too little room: the oldest blocks go, the summary and the newest stay.
        let mut long = h.clone();
        for i in 0..50 {
            long.push(ChatMessage::user(format!("question {i} {}", "y".repeat(2000))));
        }
        let text = render(&long, 3_000);
        assert!(text.starts_with("### Summary"));
        assert!(text.contains("earlier messages left out") && text.contains("question 49"));
        assert!(budget::estimate_tokens(&text) <= 3_300, "{}", budget::estimate_tokens(&text));
        // Degenerate rooms don't panic.
        let _ = render(&long, 0);
        let _ = render(&[], 0);
    }

    #[test]
    fn resume_message_copies_the_request() {
        let call = ToolCall { id: "c1".into(), name: "t".into(), arguments: "{}".into() };
        let h = vec![
            ChatMessage::system("sys"),
            ChatMessage::user("old"),
            ChatMessage::assistant("ok"),
            ChatMessage::user("do the thing"),
            toolprompt::fallback_assistant_message("", std::slice::from_ref(&call)),
            toolprompt::fallback_tool_result(&call, "r"),
        ];
        let m = resume_message(&h).unwrap();
        assert!(m.content.unwrap().starts_with("do the thing\n\n[Note: the context was compacted"));
    }

    #[test]
    fn summaries_are_cleaned_and_bounded() {
        assert_eq!(clean("```markdown\n## Goals\nx\n```"), "## Goals\nx");
        assert_eq!(clean("  ## Goals  "), "## Goals");
        assert!(clean(&"z".repeat(MAX_SUMMARY_CHARS + 5)).ends_with('…'));
    }

    #[test]
    fn tally_from_store_counts_manual_compactions_only_once() {
        let msg = |stats: Option<byob_store::MessageStats>| byob_store::StoredMessage {
            id: byob_store::MessageId(1),
            chat_id: "c".into(),
            role: byob_types::Role::Assistant,
            content: String::new(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats,
            task_id: None,
            undone: false,
            created_at: 0,
            attachments: vec![],
            model_content: None,
            steps: vec![],
        };
        let stats = byob_store::MessageStats { prompt_tokens: 100, completion_tokens: 10, elapsed_ms: 1000, model_calls: 3, context_tokens: 0 };
        let old = byob_store::MessageStats { model_calls: 0, ..stats };
        let comp = |manual| byob_store::Compaction {
            id: 1,
            chat_id: "c".into(),
            through: byob_store::MessageId(1),
            summary: String::new(),
            tokens_before: 0,
            tokens_after: 0,
            prompt_tokens: 50,
            completion_tokens: 5,
            focus: None,
            manual,
            created_at: 0,
        };
        let t = Tally::from_store(&[msg(Some(stats)), msg(Some(old)), msg(None)], &[comp(true), comp(false)]);
        assert_eq!((t.prompt_tokens, t.completion_tokens, t.model_calls, t.compactions, t.elapsed_ms), (250, 25, 5, 2, 2000));
    }
}
