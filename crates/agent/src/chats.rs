//! Chats on disk: mapping between `byob-store` rows and protocol types, chat ids, and titles
//! (a first-line heuristic at once, then a short model request after the first reply).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant};

use byob_llm::{ChatMessage, StreamEvent};
use byob_protocol::{
    ArtifactRef, ChatSummary, Delegation, DelegationState, Entry, EntryRole, FileChange, MediaKind, MediaRef, PluginCard, Review, Step, StepStatus, ToolAccess,
    TurnStats, View,
};
use byob_store::{AgentRun, Chat, MessageStats, NewStep, Role, StepAccess, StepChange, StepResult, StoredMessage};
use serde_json::{Value, json};

use crate::Input;
use crate::limits::{DETAIL_CHARS, one_line, prefix};

/// Title of a chat before anything better is known.
pub const UNTITLED: &str = "New chat";
/// Longest chat title, in characters.
pub const MAX_TITLE_CHARS: usize = 80;
/// Error recorded on replies that were streaming when byob stopped.
pub const INTERRUPTED: &str = "byob stopped before this reply finished";
/// How long the title request may take before it is abandoned.
const TITLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Stop reading the title reply after this much text (it should be a few words).
const TITLE_MAX_BYTES: usize = 400;
/// Reasoning models think first; give up if they think for this long.
const TITLE_MAX_REASONING: usize = 8 * 1024;

pub fn summary(chat: &Chat, busy: bool, workspace: Option<String>) -> ChatSummary {
    ChatSummary {
        id: chat.id.clone(),
        title: chat.title.clone(),
        updated_at: chat.updated_at,
        pinned_at: chat.pinned_at,
        busy,
        incognito: false,
        workspace,
        archived_at: chat.archived_at,
        origin: chat.origin.clone(),
    }
}

pub fn store_cursor(c: &byob_protocol::ChatCursor) -> byob_store::ChatCursor {
    byob_store::ChatCursor { updated_at: c.updated_at, id: c.id.clone() }
}

pub fn protocol_cursor(c: &byob_store::ChatCursor) -> byob_protocol::ChatCursor {
    byob_protocol::ChatCursor { updated_at: c.updated_at, id: c.id.clone() }
}

/// A fresh chat id: time-based and readable, unique within this process.
pub fn new_chat_id() -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("c{:x}{n:x}", chrono::Utc::now().timestamp_millis())
}

/// Entry id for a stored message. Message row ids are positive and monotonic.
pub fn entry_id(id: byob_store::MessageId) -> u64 {
    u64::try_from(id.0).unwrap_or(0)
}

pub fn message_id(entry: u64) -> byob_store::MessageId {
    byob_store::MessageId(i64::try_from(entry).unwrap_or(i64::MAX))
}

pub fn to_stats(s: &TurnStats) -> MessageStats {
    MessageStats {
        prompt_tokens: s.prompt_tokens,
        completion_tokens: s.completion_tokens,
        elapsed_ms: s.elapsed_ms,
        model_calls: s.model_calls,
        context_tokens: s.context_tokens,
    }
}

/// A stored compaction for clients.
pub fn compaction(c: &byob_store::Compaction) -> byob_protocol::Compaction {
    byob_protocol::Compaction {
        id: u64::try_from(c.id).unwrap_or(0),
        after_entry: entry_id(c.through),
        tokens_before: c.tokens_before,
        tokens_after: c.tokens_after,
        summary: c.summary.clone(),
        manual: c.manual,
        focus: c.focus.clone(),
        created_at: c.created_at,
    }
}

/// A stored message as a transcript entry. System and tool rows are not shown.
pub fn entry(m: StoredMessage, step_ids: &AtomicU64) -> Option<Entry> {
    let role = match m.role {
        Role::User => EntryRole::User,
        Role::Assistant => EntryRole::Assistant,
        Role::System | Role::Tool => return None,
    };
    let stats = m.stats.map(|s| TurnStats {
        prompt_tokens: s.prompt_tokens,
        completion_tokens: s.completion_tokens,
        elapsed_ms: s.elapsed_ms,
        model_calls: s.model_calls,
        context_tokens: s.context_tokens,
    });
    let steps = m.steps.into_iter().map(|s| step(s, step_ids)).collect();
    Some(Entry {
        id: entry_id(m.id),
        role,
        content: m.content,
        reasoning: m.reasoning,
        done: m.done,
        error: m.error,
        stats,
        steps,
        undoable: false,
        undone: m.undone,
        // Step media isn't stored (see `restore_step_files`); attachments are.
        attachments: m.attachments.into_iter().map(|a| MediaRef::new(a.path, a.size)).collect(),
    })
}

/// A message's attachments, for the store: the paths of the saved files, not their bytes,
/// and the tables' previews the model was sent (by path).
pub fn store_attachments(attachments: &[MediaRef], previews: &BTreeMap<String, String>) -> Vec<byob_store::Attachment> {
    attachments.iter().map(|a| byob_store::Attachment { path: a.path.clone(), size: a.size, preview: previews.get(&a.path).cloned() }).collect()
}

/// A stored step for display. A step without a result was cut off when byob stopped.
fn step(s: byob_store::Step, step_ids: &AtomicU64) -> Step {
    let (summary, at) = step_args(&s.args);
    let (status, detail, changes, views, review) = match s.result {
        None => (StepStatus::Failed, "interrupted".to_owned(), Vec::new(), Vec::new(), None),
        Some(r) => {
            let status = if r.failed { StepStatus::Failed } else { StepStatus::Done };
            let review = stored_review(r.card.as_ref());
            (status, one_line(&r.output, DETAIL_CHARS), r.changes.iter().map(from_change).collect(), stored_views(r.card), review)
        }
    };
    let detail = if detail.is_empty() { summary } else { detail };
    Step {
        id: step_ids.fetch_add(1, Ordering::Relaxed),
        tool: s.tool,
        title: s.title,
        access: from_access(s.access),
        status,
        detail,
        changes,
        at,
        preview: None,
        media: Vec::new(),
        artifacts: Vec::new(),
        delegation: None,
        ask: None,
        views,
        review,
    }
}

/// The reviewer's verdict kept with a step (Reviewed approvals): an item `{"review": …}` of
/// its stored card array, which builds without it skip (it isn't a view).
fn stored_review(card: Option<&Value>) -> Option<Review> {
    let item = card?.as_array()?.iter().find_map(|v| v.get("review"))?;
    let mut r: Review = serde_json::from_value(item.clone()).ok()?;
    r.reason = one_line(&r.reason, byob_protocol::review::MAX_REVIEW_REASON_CHARS);
    Some(r)
}

/// What a step keeps beside it: its views, then the reviewer's verdict (see [`stored_review`]).
/// A review still being asked isn't kept: it says nothing about the call once it's over.
fn stored_card(step: &Step) -> Option<Value> {
    let review = step.review.as_ref().filter(|r| !r.pending());
    if step.views.is_empty() && review.is_none() {
        return None;
    }
    let mut items: Vec<Value> = step.views.iter().filter_map(|v| serde_json::to_value(v).ok()).collect();
    if let Some(r) = review {
        items.push(json!({ "review": r }));
    }
    Some(Value::Array(items))
}

/// The views a step showed, from its stored card: an array of views (since protocol 13), or
/// a bare plugin card (protocol 12 rows; older ones have none). What doesn't parse or is
/// too big is left out: it was only decoration.
fn stored_views(card: Option<Value>) -> Vec<View> {
    match card {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| serde_json::from_value::<View>(v).ok())
            .filter(|v| v.check().is_ok())
            .take(byob_protocol::view::MAX_STEP_VIEWS)
            .collect(),
        Some(old @ Value::Object(_)) => serde_json::from_value::<PluginCard>(old).ok().map(|c| View::of(&c)).into_iter().collect(),
        _ => Vec::new(),
    }
}

/// Where each stored run belongs: (entry id, index into that entry's steps). Runs whose
/// step can't be found are left out (`None`).
pub fn run_links(messages: &[StoredMessage], runs: &[AgentRun]) -> Vec<Option<(u64, usize)>> {
    runs.iter()
        .map(|r| {
            let m = messages.iter().find(|m| m.id == r.parent)?;
            let i = m.steps.iter().position(|s| s.seq == r.step_seq)?;
            Some((entry_id(m.id), i))
        })
        .collect()
}

/// Put stored subagent runs into the `delegate` steps that started them.
pub fn attach_runs(entries: &mut [Entry], links: Vec<Option<(u64, usize)>>, runs: Vec<AgentRun>, step_ids: &AtomicU64) {
    for (link, run) in links.into_iter().zip(runs) {
        let Some((entry, i)) = link else { continue };
        let Some(step) = entries.iter_mut().find(|e| e.id == entry).and_then(|e| e.steps.get_mut(i)) else { continue };
        step.delegation = Some(Box::new(delegation(run, step_ids)));
    }
}

/// A stored run as a step's delegation. One that never finished was cut off when byob stopped.
fn delegation(run: AgentRun, step_ids: &AtomicU64) -> Delegation {
    let (state, error) = match (run.done, run.error) {
        (false, _) => (DelegationState::Stopped, Some("interrupted".to_owned())),
        (true, None) => (DelegationState::Done, None),
        (true, Some(e)) if e == "stopped" || e.starts_with("time limit") => (DelegationState::Stopped, Some(e)),
        (true, Some(e)) => (DelegationState::Failed, Some(e)),
    };
    let stats = run.stats.unwrap_or_default();
    Delegation {
        agent: run.agent,
        task: run.task,
        model: run.model,
        // Not stored: a reloaded card names the model id.
        profile: None,
        state,
        content: run.content,
        reasoning: run.reasoning,
        steps: run.steps.into_iter().map(|s| step(s, step_ids)).collect(),
        prompt_tokens: stats.prompt_tokens,
        completion_tokens: stats.completion_tokens,
        error,
    }
}

/// What we store as a step's "args": the one-line argument summary the user saw, and the
/// step's offset into the reply (for interleaving). Older or foreign rows may be anything.
pub fn new_step(step: &Step) -> NewStep {
    NewStep { tool: step.tool.clone(), title: step.title.clone(), access: to_access(step.access), args: json!({ "summary": step.detail, "at": step.at }) }
}

fn step_args(args: &Value) -> (String, usize) {
    let summary = match args.get("summary") {
        Some(Value::String(s)) => s.clone(),
        _ => one_line(&args.to_string(), DETAIL_CHARS),
    };
    let at = args.get("at").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or(0);
    (summary, at)
}

pub fn step_result(step: &Step) -> StepResult {
    StepResult {
        output: step.detail.clone(),
        failed: step.status != StepStatus::Done,
        changes: step.changes.iter().filter_map(to_change).collect(),
        card: stored_card(step),
        title: Some(step.title.clone()),
    }
}

fn to_access(a: ToolAccess) -> StepAccess {
    match a {
        ToolAccess::Read => StepAccess::Read,
        ToolAccess::Write => StepAccess::Write,
        ToolAccess::Network => StepAccess::Network,
        ToolAccess::Execute => StepAccess::Execute,
    }
}

fn from_access(a: StepAccess) -> ToolAccess {
    match a {
        StepAccess::Read => ToolAccess::Read,
        StepAccess::Write => ToolAccess::Write,
        StepAccess::Network => ToolAccess::Network,
        StepAccess::Execute => ToolAccess::Execute,
    }
}

fn to_change(c: &FileChange) -> Option<StepChange> {
    Some(match c {
        FileChange::Created { path } => StepChange::Created { path: path.into() },
        FileChange::Modified { path } => StepChange::Modified { path: path.into() },
        FileChange::Deleted { path } => StepChange::Deleted { path: path.into() },
        FileChange::Moved { from, to } => StepChange::Moved { from: from.into(), to: to.into() },
        FileChange::Other => return None,
    })
}

fn from_change(c: &StepChange) -> FileChange {
    let s = |p: &std::path::Path| p.display().to_string();
    match c {
        StepChange::Created { path } => FileChange::Created { path: s(path) },
        StepChange::Modified { path } => FileChange::Modified { path: s(path) },
        StepChange::Deleted { path } => FileChange::Deleted { path: s(path) },
        StepChange::Moved { from, to } => FileChange::Moved { from: s(from), to: s(to) },
    }
}

/// Steps loaded from the store only have their file changes. Rebuild from those what a
/// live step carried: the charts and images it made, and the artifact versions.
pub fn restore_step_files(entries: &mut [Entry], artifacts: &[byob_protocol::Artifact]) {
    let same = |a: &str, b: &str| {
        let (a, b) = (a.replace('\\', "/"), b.replace('\\', "/"));
        a == b || a.ends_with(&format!("/{b}"))
    };
    for step in entries.iter_mut().flat_map(|e| e.steps.iter_mut()) {
        if step.status != StepStatus::Done {
            continue;
        }
        let made: Vec<&str> = step
            .changes
            .iter()
            .filter_map(|c| match c {
                FileChange::Created { path } | FileChange::Modified { path } | FileChange::Moved { to: path, .. } => Some(path.as_str()),
                FileChange::Deleted { .. } | FileChange::Other => None,
            })
            .collect();
        for path in made {
            let r = MediaRef::new(path, 0);
            if r.kind != MediaKind::File && !step.media.iter().any(|m| m.path == r.path) {
                step.media.push(r);
            }
            let found = byob_tools::artifact::parse_version_path(path).or_else(|| {
                artifacts.iter().find_map(|a| a.versions.iter().find(|v| same(path, &v.path)).map(|v| ArtifactRef { id: a.id.clone(), version: v.n }))
            });
            if let Some(r) = found.filter(|r| artifacts.iter().any(|a| a.id == r.id) && !step.artifacts.contains(r)) {
                step.artifacts.push(r);
            }
        }
    }
}

/// A title from the first message: its first non-empty line, shortened.
pub fn heuristic_title(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let title = clean_title(line, 48);
    if title.is_empty() { UNTITLED.to_owned() } else { title }
}

/// Normalize a title from a user or a model: one line, no wrapping quotes or "Title:"
/// prefix, at most `max` characters.
pub fn clean_title(raw: &str, max: usize) -> String {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = line.strip_prefix("Title:").or_else(|| line.strip_prefix("title:")).unwrap_or(line);
    let line = line.trim().trim_matches(|c: char| matches!(c, '"' | '\'' | '*' | '#' | '`' | '“' | '”')).trim();
    let line = line.strip_suffix('.').unwrap_or(line);
    one_line(line, max)
}

/// Ask the model for a short title in the background; the answer arrives as
/// [`Input::Titled`]. `utility` (the `utility` model role) is asked first when set, and if
/// its request fails, `llm` (the chat's model) once. Never streams to clients and gives up
/// quietly.
pub fn spawn_titler(utility: Option<byob_llm::Client>, llm: byob_llm::Client, chat: String, user: String, reply: String, inbox: Sender<Input>, sam: bool) {
    let spawned = thread::Builder::new().name("byob-title".into()).spawn(move || {
        let convo = format!("User: {}\n\nAssistant: {}", prefix(&user, 1500), prefix(&reply, 1500));
        let messages = vec![
            ChatMessage::system(
                "You name conversations. Reply with only a short title (2 to 6 words) for the conversation below: no quotes, no punctuation at the end.",
            ),
            ChatMessage::user(convo),
        ];
        let session = sam.then_some(chat.as_str());
        let title = match utility.map(|u| ask_title(&u, &messages, None)) {
            Some(Ok(title)) => title,
            Some(Err(e)) => {
                log::info!("chat title request to the utility model failed ({e}); asking the chat's model");
                ask_title(&llm, &messages, session).unwrap_or_else(|e| fail(&e))
            }
            None => ask_title(&llm, &messages, session).unwrap_or_else(|e| fail(&e)),
        };
        if let Some(title) = title {
            let _ = inbox.send(Input::Titled { chat, title });
        }
    });
    if let Err(e) = spawned {
        log::warn!("could not start the title request: {e}");
    }
}

fn fail(e: &str) -> Option<String> {
    log::info!("chat title request failed: {e}");
    None
}

/// One title request: the title (`None`: the model gave none), or why the request failed.
fn ask_title(llm: &byob_llm::Client, messages: &[ChatMessage], session: Option<&str>) -> Result<Option<String>, String> {
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let (mut content, mut reasoning) = (0usize, 0usize);
    let hint = byob_llm::StreamHint { slot: None, session, ..Default::default() };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let until = byob_llm::StopWhen { cancel: &cancel, also: None, deadline: started.checked_add(TITLE_TIMEOUT) };
        llm.stream_chat_with_hint_until(messages, &[], hint, until, |ev| {
            match ev {
                StreamEvent::Content(t) => content = content.saturating_add(t.len()),
                StreamEvent::Reasoning(t) => reasoning = reasoning.saturating_add(t.len()),
            }
            if content > TITLE_MAX_BYTES || reasoning > TITLE_MAX_REASONING || started.elapsed() > TITLE_TIMEOUT {
                cancel.store(true, Ordering::Relaxed);
            }
        })
    }));
    match result {
        Ok(Ok(out)) => Ok(Some(clean_title(&out.content, MAX_TITLE_CHARS)).filter(|t| !t.is_empty())),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("internal error".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_steps_views_are_stored_with_it_and_old_plugin_cards_still_read() {
        let card = byob_protocol::PluginCard {
            plugin: "scratch".into(),
            scope: byob_protocol::PluginScope::Chat,
            action: byob_protocol::PluginAction::Made,
            tools: vec!["c2f".into()],
            added: vec!["c2f".into()],
            removed: vec![],
            test: Some(byob_protocol::PluginTest { ok: true, output: "212".into() }),
            problems: vec![],
            missing_settings: vec!["API key".into()],
        };
        let live = Step {
            id: 7,
            tool: "make_tool".into(),
            title: "Make tool c2f".into(),
            access: ToolAccess::Execute,
            status: StepStatus::Done,
            detail: "made c2f".into(),
            changes: vec![],
            at: 3,
            media: vec![],
            preview: None,
            artifacts: vec![],
            delegation: None,
            ask: None,
            review: None,
            views: vec![
                View::of(&card),
                // A plugin's view this build has no renderer for: kept as it is.
                View { kind: "sheets.grid".into(), v: 3, data: json!({"rows": [[1, 2]]}), fallback: "a grid".into(), owner: None },
            ],
        };
        let new = new_step(&live);
        let stored = byob_store::Step {
            message_id: byob_store::MessageId(1),
            seq: 1,
            tool: new.tool,
            title: new.title,
            access: new.access,
            args: new.args,
            result: Some(step_result(&live)),
        };
        assert!(stored.result.as_ref().unwrap().card.as_ref().is_some_and(Value::is_array));
        let back = step(stored.clone(), &AtomicU64::new(1));
        assert_eq!(back.views, live.views);
        assert_eq!(back.view::<byob_protocol::PluginCard>(), Some(card.clone()));
        assert_eq!((back.at, back.detail.as_str()), (3, "made c2f"));
        let with_card = |c: Option<Value>| {
            let mut s = stored.clone();
            if let Some(r) = s.result.as_mut() {
                r.card = c;
            }
            step(s, &AtomicU64::new(1)).views
        };
        // A protocol-12 row: the bare plugin card, read as its view.
        assert_eq!(with_card(Some(serde_json::to_value(&card).unwrap())), vec![View::of(&card)]);
        // Rows from before cards were stored, a card that doesn't parse, views that are bad.
        assert!(with_card(None).is_empty());
        assert!(with_card(Some(json!({"plugin": 5}))).is_empty());
        let bad = with_card(Some(json!([{"kind": "NOT OK"}, {"nokind": 1}, {"kind": "x.y", "fallback": "ok"}])));
        assert_eq!(bad.iter().map(|v| v.kind.as_str()).collect::<Vec<_>>(), ["x.y"]);
        // No views: no card.
        assert_eq!(step_result(&Step { views: vec![], ..live }).card, None);
    }

    #[test]
    fn titles_are_cleaned() {
        assert_eq!(heuristic_title("\n\n  Plan my trip to Rome\nwith details"), "Plan my trip to Rome");
        assert_eq!(heuristic_title("   "), UNTITLED);
        assert_eq!(clean_title("Title: \"Rome Trip Plans.\"", 80), "Rome Trip Plans");
        assert_eq!(clean_title("**Budget review**\nextra", 80), "Budget review");
        assert_eq!(heuristic_title(&"word ".repeat(40)).chars().count(), 48);
    }

    #[test]
    fn steps_round_trip_through_store_types() {
        let s = Step {
            id: 1,
            tool: "write_file".into(),
            title: "Write a.txt".into(),
            access: ToolAccess::Write,
            status: StepStatus::Done,
            detail: "ok".into(),
            changes: vec![FileChange::Moved { from: "a".into(), to: "b".into() }],
            at: 12,
            preview: None,
            media: vec![],
            artifacts: vec![],
            delegation: None,
            ask: None,
            views: vec![],
            review: None,
        };
        let new = new_step(&s);
        let stored = byob_store::Step {
            message_id: byob_store::MessageId(3),
            seq: 1,
            tool: new.tool,
            title: new.title,
            access: new.access,
            args: new.args,
            result: Some(step_result(&s)),
        };
        let back = step(stored.clone(), &AtomicU64::new(7));
        assert_eq!(back, Step { id: 7, ..s });
        let cut = step(byob_store::Step { result: None, args: Value::String("raw".into()), ..stored }, &AtomicU64::new(0));
        assert_eq!((cut.status, cut.detail.as_str(), cut.at), (StepStatus::Failed, "interrupted", 0));
    }

    /// The reviewer's verdict is kept with the step's card, beside its views, and a build
    /// that reads views only skips it.
    #[test]
    fn reviews_are_kept_with_the_step() {
        let review = Review { decision: byob_protocol::ReviewDecision::Approve, reason: "builds the project".into() };
        let view = View { kind: "x.y".into(), v: 1, data: json!({}), fallback: "card".into(), owner: None };
        for views in [vec![], vec![view]] {
            let s = Step {
                id: 1,
                tool: "run_command".into(),
                title: "Ran cargo build".into(),
                access: ToolAccess::Execute,
                status: StepStatus::Done,
                detail: "ok".into(),
                changes: vec![],
                at: 0,
                preview: None,
                media: vec![],
                artifacts: vec![],
                delegation: None,
                ask: None,
                views,
                review: Some(review.clone()),
            };
            let new = new_step(&s);
            let result = step_result(&s);
            let card = result.card.clone();
            let stored = byob_store::Step {
                message_id: byob_store::MessageId(3),
                seq: 1,
                tool: new.tool,
                title: new.title,
                access: new.access,
                args: new.args,
                result: Some(result),
            };
            assert_eq!(step(stored, &AtomicU64::new(7)), Step { id: 7, ..s.clone() });
            // Older builds read the card as views only.
            assert_eq!(stored_views(card), s.views);
            // A review still being asked when the step was saved isn't kept.
            let asking = Step { review: Some(Review { decision: byob_protocol::ReviewDecision::Pending, reason: String::new() }), ..s.clone() };
            assert_eq!(stored_review(stored_card(&asking).as_ref()), None);
            assert_eq!(stored_card(&asking).is_none(), s.views.is_empty());
        }
    }
}
