//! Row types. These are the store's own serde types; the engine maps protocol/tool types to
//! and from them so the on-disk format doesn't change when the wire format does.

use std::path::PathBuf;

pub use byob_types::Role;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Milliseconds since the Unix epoch (UTC).
pub type Millis = i64;

/// Row id of a message. Monotonic within a database, so it also orders a chat.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct MessageId(pub i64);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub id: String,
    pub title: String,
    /// Folder the chat works in.
    pub workspace: PathBuf,
    pub created_at: Millis,
    /// Bumped by new messages (and finished replies); the list is ordered by it.
    pub updated_at: Millis,
    /// When it was pinned, if it is.
    pub pinned_at: Option<Millis>,
    /// When it was archived, if it is: kept, but out of the way in the list.
    pub archived_at: Option<Millis>,
    /// What made it, when not a person: a routine's id for that routine's runs.
    pub origin: Option<String>,
}

impl Chat {
    pub fn pinned(&self) -> bool {
        self.pinned_at.is_some()
    }

    /// Cursor that continues a listing after this chat.
    pub fn cursor(&self) -> ChatCursor {
        ChatCursor { updated_at: self.updated_at, id: self.id.clone() }
    }
}

/// Keyset position in the recent-first chat list (stable while chats are added).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCursor {
    pub updated_at: Millis,
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatPage {
    pub chats: Vec<Chat>,
    /// Pass back to get the next page; `None` when this was the last one.
    pub next: Option<ChatCursor>,
}

/// Token and timing figures for a finished reply. Unknown fields in stored JSON are ignored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MessageStats {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub elapsed_ms: u64,
    /// Model requests the reply took (tool rounds and compactions included); 0 in rows
    /// written before this was recorded.
    pub model_calls: u64,
    /// How full the context was at the end (the last request's prompt and completion); 0 in
    /// rows written before this was recorded.
    pub context_tokens: u64,
}

/// What to insert. Assistant replies usually start empty with `done: false` and are then
/// filled by [`crate::Store::append_message_text`] / [`crate::Store::finish_message`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewMessage {
    pub role: Role,
    pub content: String,
    pub reasoning: String,
    pub done: bool,
    /// Groups the undo journal entries this message's tool calls recorded.
    pub task_id: Option<String>,
    /// Files the user attached, in order (see [`Attachment`]).
    pub attachments: Vec<Attachment>,
    /// What the model was sent for this message, where it isn't `content` (a `/command`'s
    /// expansion, a routine's or a phone's note): later requests send that again.
    pub model_content: Option<String>,
    /// The companion whose message this is (its id), for its chats and rooms; `None`: byob's
    /// own reply, or the user's message.
    pub actor: Option<String>,
}

impl NewMessage {
    /// A complete user message.
    pub fn user(content: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: content.into(),
            reasoning: String::new(),
            done: true,
            task_id: None,
            attachments: Vec::new(),
            model_content: None,
            actor: None,
        }
    }

    /// An empty assistant reply about to stream.
    pub fn assistant_streaming(task_id: Option<String>) -> Self {
        Self {
            role: Role::Assistant,
            content: String::new(),
            reasoning: String::new(),
            done: false,
            task_id,
            attachments: Vec::new(),
            model_content: None,
            actor: None,
        }
    }
}

/// A file attached to a user message: a reference to where the upload was saved (the bytes
/// stay there, not in the store). Read back, it may name a file that is gone or a path that
/// was tampered with; the engine checks before using it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    /// Relative to the chat's workspace (`uploads/photo.png`).
    pub path: String,
    /// Size in bytes when attached.
    #[serde(default)]
    pub size: u64,
    /// What the model was told about a table when it was first sent (its first rows), so
    /// later requests send the same even if the file changed; `None` for other files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// Most attachments kept per message when reading one back.
pub const MAX_STORED_ATTACHMENTS: usize = 32;
/// Longest attachment path kept when reading one back (bytes).
const MAX_ATTACHMENT_PATH: usize = 4096;
/// Longest table preview kept when reading one back (bytes); a longer one is left out.
const MAX_ATTACHMENT_PREVIEW: usize = 16 * 1024;

/// Attachments as stored (JSON); `None` for none.
pub(crate) fn attachments_json(a: &[Attachment]) -> serde_json::Result<Option<String>> {
    if a.is_empty() { Ok(None) } else { serde_json::to_string(a).map(Some) }
}

/// Stored attachments, bounded: at most [`MAX_STORED_ATTACHMENTS`], empty and overlong
/// paths dropped, overlong previews left out.
pub(crate) fn sane_attachments(a: Vec<Attachment>) -> Vec<Attachment> {
    a.into_iter()
        .filter(|a| !a.path.is_empty() && a.path.len() <= MAX_ATTACHMENT_PATH)
        .map(|a| Attachment { preview: a.preview.filter(|p| p.len() <= MAX_ATTACHMENT_PREVIEW), ..a })
        .take(MAX_STORED_ATTACHMENTS)
        .collect()
}

/// Attachments from a stored JSON value, leniently: anything but an array reads as none, an
/// item that isn't an attachment is left out, then [`sane_attachments`]. A damaged value
/// never costs the message it is on.
pub(crate) fn attachments_from_value(v: serde_json::Value) -> Vec<Attachment> {
    let serde_json::Value::Array(items) = v else { return Vec::new() };
    sane_attachments(items.into_iter().filter_map(|i| serde_json::from_value(i).ok()).collect())
}

/// `deserialize_with` for [`attachments_from_value`] (the folder store's events).
pub(crate) fn lenient_attachments<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Attachment>, D::Error> {
    Ok(attachments_from_value(serde_json::Value::deserialize(d)?))
}

/// [`attachments_from_value`] of a stored JSON text; damaged JSON reads as none (`id` names
/// the message in the warning).
pub(crate) fn parse_attachments(json: Option<&str>, id: i64) -> Vec<Attachment> {
    let Some(json) = json.filter(|j| !j.trim().is_empty()) else { return Vec::new() };
    match serde_json::from_str::<serde_json::Value>(json) {
        Ok(v) => attachments_from_value(v),
        Err(e) => {
            log::warn!("byob-store: message {id}: ignoring bad attachments: {e}");
            Vec::new()
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredMessage {
    pub id: MessageId,
    pub chat_id: String,
    pub role: Role,
    pub content: String,
    pub reasoning: String,
    /// False while streaming — or if byob stopped mid-reply (the engine may mark those failed).
    pub done: bool,
    pub error: Option<String>,
    pub stats: Option<MessageStats>,
    pub task_id: Option<String>,
    /// The user undid this message's file changes.
    pub undone: bool,
    pub created_at: Millis,
    /// Files the user attached, in order (none on messages saved before byob kept them).
    pub attachments: Vec<Attachment>,
    /// What the model was sent, where it differs from `content` (see
    /// [`NewMessage::model_content`]); `None` on messages saved before byob kept it.
    pub model_content: Option<String>,
    /// The companion whose message this is (see [`NewMessage::actor`]); `None` on messages
    /// saved before byob kept it.
    pub actor: Option<String>,
    /// The latest thumb the user gave it (`up`, `down`); `None` for none.
    pub feedback: Option<String>,
    /// Tool calls made while producing this message, by `seq`.
    pub steps: Vec<Step>,
}

/// What a tool call may do; mirrors the permission gate's levels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StepAccess {
    Read,
    Write,
    Network,
    Execute,
}

impl StepAccess {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Network => "network",
            Self::Execute => "execute",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "read" => Self::Read,
            "write" => Self::Write,
            "network" => Self::Network,
            "execute" => Self::Execute,
            _ => return None,
        })
    }
}

/// A file-system effect of a tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StepChange {
    Created { path: PathBuf },
    Modified { path: PathBuf },
    Deleted { path: PathBuf },
    Moved { from: PathBuf, to: PathBuf },
}

/// The start of a tool call, recorded before it runs.
#[derive(Debug, Clone, PartialEq)]
pub struct NewStep {
    pub tool: String,
    pub title: String,
    pub access: StepAccess,
    pub args: Value,
}

/// How a tool call ended.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepResult {
    /// Truncated to [`crate::MAX_STEP_OUTPUT`] bytes when stored.
    pub output: String,
    pub failed: bool,
    pub changes: Vec<StepChange>,
    /// What the step showed beside it, as the client protocol's JSON: an array of views
    /// (protocol 13 on), or a bare plugin card (rows written by protocol 12). The store keeps
    /// it without looking inside. Steps of subagent runs don't keep one.
    pub card: Option<Value>,
    /// The title it ended with ("Wrote notes.md" for "Write notes.md"); `None` keeps the
    /// one it started with. Read back as part of the step, not here.
    pub title: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Step {
    pub message_id: MessageId,
    /// 1-based position within the message.
    pub seq: i64,
    pub tool: String,
    pub title: String,
    pub access: StepAccess,
    pub args: Value,
    /// `None` while the call is still running (or byob stopped during it).
    pub result: Option<StepResult>,
}

/// A context compaction to record: `summary` stands in for every message of the chat up to
/// and including `through` (`MessageId(0)`: none of the stored messages).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NewCompaction {
    pub through: MessageId,
    pub summary: String,
    /// Estimated tokens of the request before and after compacting.
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// Usage of the summary request itself.
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    /// What the user asked the summary to keep (`/compact <focus>`).
    pub focus: Option<String>,
    /// Asked for by the user rather than triggered by the context threshold.
    pub manual: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compaction {
    pub id: i64,
    pub chat_id: String,
    pub through: MessageId,
    pub summary: String,
    pub tokens_before: u64,
    pub tokens_after: u64,
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub focus: Option<String>,
    pub manual: bool,
    pub created_at: Millis,
}

/// Who an always-allow grant applies to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum GrantScope {
    Global,
    Chat(String),
}

/// One reversible file-system change, as recorded by the undo journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UndoOp {
    Created {
        path: PathBuf,
    },
    /// `backup` holds the previous content.
    Replaced {
        path: PathBuf,
        backup: PathBuf,
    },
    Moved {
        from: PathBuf,
        to: PathBuf,
    },
    /// `backup` is `None` when the file was too big to copy first.
    Deleted {
        path: PathBuf,
        backup: Option<PathBuf>,
    },
}

/// A subagent run to record: a child thread started by a `delegate` step (`step_seq`) of
/// assistant message `parent`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAgentRun {
    /// Unique in the store; `[A-Za-z0-9_-]{1,64}` (it names a folder in the folder backend).
    pub id: String,
    pub parent: MessageId,
    pub step_seq: i64,
    /// The agent definition's name (`general` for the default worker).
    pub agent: String,
    /// What the parent asked it to do.
    pub task: String,
    /// The model it ran on.
    pub model: String,
}

/// A recorded subagent run with its streamed text and tool steps.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentRun {
    pub id: String,
    pub chat_id: String,
    pub parent: MessageId,
    pub step_seq: i64,
    pub agent: String,
    pub task: String,
    pub model: String,
    pub content: String,
    pub reasoning: String,
    /// False while running, or if byob stopped during it.
    pub done: bool,
    pub error: Option<String>,
    pub stats: Option<MessageStats>,
    pub created_at: Millis,
    /// Its tool calls by `seq` (`message_id` is `parent`).
    pub steps: Vec<Step>,
}

/// Is `id` usable as an agent run id?
pub fn agent_run_id_ok(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}
