//! [`ChatStore`]: the storage interface the engine talks to, implemented by the SQLite
//! [`Store`] and the plain-files [`FolderStore`]; plus [`open_backend`] and [`export`].

use std::path::{Path, PathBuf};

use crate::error::Result;
use crate::folder::FolderStore;
use crate::model::{
    AgentRun, Chat, ChatCursor, ChatPage, Compaction, GrantScope, MessageId, MessageStats, NewAgentRun, NewCompaction, NewMessage, NewStep, Step, StepResult,
    StoredMessage, UndoOp,
};
use crate::paths::Paths;
use crate::settings::{Settings, StorageKind};
use crate::store::{MAX_PAGE, Store};

/// Chats, messages (including streamed updates), tool steps, context compactions,
/// always-allow grants and the undo journal. Method names, types and semantics are those of the original SQLite
/// [`Store`]; see its inherent methods for the details of each.
///
/// Implementations are `Send` but need not be `Sync`: the engine owns its store on its
/// Most chats [`ChatStore::find_chats`]'s default reads (the most recent).
pub const FIND_SCAN: usize = 500;

/// state thread. Message ids are only meaningful to the store that issued them.
pub trait ChatStore: Send {
    /// Which backend this is.
    fn kind(&self) -> StorageKind;
    /// The database file or the root folder.
    fn path(&self) -> &Path;

    // ---- chats ----
    fn create_chat(&self, id: &str, title: &str, workspace: &Path) -> Result<Chat>;
    fn chat(&self, id: &str) -> Result<Option<Chat>>;
    /// Most recently active first, `limit` (≤ [`MAX_PAGE`]) at a time, keyset-paginated.
    fn list_chats(&self, limit: usize, after: Option<&ChatCursor>) -> Result<ChatPage>;
    /// Pinned chats, most recently pinned first.
    fn pinned_chats(&self) -> Result<Vec<Chat>>;
    /// Chats (not archived) matching `words` anywhere in the title or a message, best first
    /// (see [`Store::find_chats`]). This default reads the [`FIND_SCAN`] most recent chats.
    fn find_chats(&self, words: &[&str], limit: usize) -> Result<Vec<Chat>> {
        let words: Vec<String> = words.iter().map(|w| w.trim().to_lowercase()).filter(|w| !w.is_empty()).take(crate::MAX_FIND_WORDS).collect();
        if words.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let (mut scored, mut after, mut read) = (Vec::new(), None, 0);
        while read < FIND_SCAN {
            let page = self.list_chats(MAX_PAGE, after.as_ref())?;
            read += page.chats.len();
            for c in page.chats.into_iter().filter(|c| c.archived_at.is_none()) {
                let title = c.title.to_lowercase();
                let texts: Vec<String> = self.messages(&c.id)?.into_iter().map(|m| m.content.to_lowercase()).collect();
                let score: usize =
                    words.iter().map(|w| 3 * usize::from(title.contains(w.as_str())) + usize::from(texts.iter().any(|t| t.contains(w.as_str())))).sum();
                if score > 0 {
                    scored.push((score, c));
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        // Stable: within a score, the list's most-recent-first order stays.
        scored.sort_by_key(|a| std::cmp::Reverse(a.0));
        Ok(scored.into_iter().take(limit.min(MAX_PAGE)).map(|(_, c)| c).collect())
    }
    /// The text of a chat's latest reply that has any.
    fn last_reply(&self, id: &str) -> Result<Option<String>> {
        Ok(self.messages(id)?.into_iter().rev().find(|m| m.role == crate::model::Role::Assistant && !m.content.trim().is_empty()).map(|m| m.content))
    }
    fn rename_chat(&self, id: &str, title: &str) -> Result<()>;
    fn set_chat_workspace(&self, id: &str, workspace: &Path) -> Result<()>;
    /// Pin a chat or unpin it (pinning an archived chat brings it back).
    fn pin_chat(&self, id: &str, pinned: bool) -> Result<()>;
    /// Archive a chat or bring it back (archiving unpins it).
    fn archive_chat(&self, id: &str, archived: bool) -> Result<()>;
    /// Set (or clear) what made a chat: a routine's id for its runs.
    fn set_chat_origin(&self, id: &str, origin: Option<&str>) -> Result<()>;
    /// Delete a chat with everything in it; returns the task ids whose journals went with it.
    fn delete_chat(&self, id: &str) -> Result<Vec<String>>;

    // ---- messages ----
    fn append_message(&self, chat_id: &str, m: &NewMessage) -> Result<MessageId>;
    /// Append batched stream deltas (every ~250 ms, not per token).
    fn append_message_text(&self, id: MessageId, content: &str, reasoning: &str) -> Result<()>;
    fn update_message(&self, id: MessageId, content: &str, reasoning: &str, done: bool) -> Result<()>;
    fn finish_message(&self, id: MessageId, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()>;
    fn set_message_undone(&self, id: MessageId, undone: bool) -> Result<()>;
    /// Keep the latest thumb on a message (`up`, `down`; `None` takes it back).
    fn set_message_feedback(&self, id: MessageId, feedback: Option<&str>) -> Result<()>;
    /// Close every reply still streaming (after a crash), with `error`. Returns how many.
    fn finish_interrupted(&self, error: &str) -> Result<usize>;
    fn message(&self, id: MessageId) -> Result<Option<StoredMessage>>;
    fn messages(&self, chat_id: &str) -> Result<Vec<StoredMessage>>;
    /// Whether the user wrote in `chat_id` after message `after` (answered what it said).
    fn user_wrote_after(&self, chat_id: &str, after: MessageId) -> Result<bool> {
        Ok(self.messages(chat_id)?.iter().any(|m| m.id.0 > after.0 && m.role == crate::model::Role::User))
    }
    fn delete_messages_from(&self, chat_id: &str, from: MessageId) -> Result<usize>;

    // ---- steps ----
    fn add_step(&self, message_id: MessageId, step: &NewStep) -> Result<i64>;
    fn finish_step(&self, message_id: MessageId, seq: i64, result: &StepResult) -> Result<()>;
    fn steps(&self, message_id: MessageId) -> Result<Vec<Step>>;
    fn delete_steps(&self, message_id: MessageId) -> Result<usize>;

    // ---- compactions ----
    /// Record a compaction of `chat_id` (summary cut to a few hundred KB). `NotFound` if
    /// there's no such chat.
    fn add_compaction(&self, chat_id: &str, c: &NewCompaction) -> Result<Compaction>;
    /// A chat's compactions, oldest first (empty for an unknown chat). Deleting messages
    /// drops the compactions that covered any of them; deleting the chat drops them all.
    fn compactions(&self, chat_id: &str) -> Result<Vec<Compaction>>;

    // ---- subagent runs ----
    /// Record a subagent run (a child thread) started by step `run.step_seq` of message
    /// `run.parent`, which must be in `chat_id`. Deleting that message (or the chat) drops it.
    fn add_agent_run(&self, chat_id: &str, run: &NewAgentRun) -> Result<()>;
    /// Append batched stream deltas of a run.
    fn append_agent_text(&self, chat_id: &str, run_id: &str, content: &str, reasoning: &str) -> Result<()>;
    /// Record a run's tool call before it runs; returns its 1-based `seq` within the run.
    fn add_agent_step(&self, chat_id: &str, run_id: &str, step: &NewStep) -> Result<i64>;
    fn finish_agent_step(&self, chat_id: &str, run_id: &str, seq: i64, result: &StepResult) -> Result<()>;
    fn finish_agent_run(&self, chat_id: &str, run_id: &str, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()>;
    /// A chat's runs, oldest first, with their steps (empty for an unknown chat). Runs whose
    /// parent message is gone are not listed.
    fn agent_runs(&self, chat_id: &str) -> Result<Vec<AgentRun>>;

    // ---- grants ----
    fn grant(&self, scope: &GrantScope, tool: &str) -> Result<()>;
    fn revoke(&self, scope: &GrantScope, tool: &str) -> Result<bool>;
    fn is_allowed(&self, chat_id: &str, tool: &str) -> Result<bool>;
    fn grants(&self, scope: &GrantScope) -> Result<Vec<String>>;

    // ---- undo journal ----
    fn add_undo_op(&self, task_id: &str, op: &UndoOp) -> Result<i64>;
    fn undo_ops(&self, task_id: &str) -> Result<Vec<UndoOp>>;
    fn delete_undo_ops(&self, task_id: &str) -> Result<usize>;

    // ---- workspaces ----
    /// Per folder chats work in: how many chats and the latest activity, most recent
    /// first. Pages through every chat (a few ms per thousand).
    fn folder_stats(&self) -> Result<Vec<FolderStats>> {
        let mut by: std::collections::BTreeMap<PathBuf, FolderStats> = std::collections::BTreeMap::new();
        let mut after = None;
        loop {
            let page = self.list_chats(MAX_PAGE, after.as_ref())?;
            for c in &page.chats {
                let s = by.entry(c.workspace.clone()).or_insert_with(|| FolderStats { folder: c.workspace.clone(), chats: 0, updated_at: c.updated_at });
                s.chats = s.chats.saturating_add(1);
                s.updated_at = s.updated_at.max(c.updated_at);
            }
            match page.next {
                Some(n) if !page.chats.is_empty() => after = Some(n),
                _ => break,
            }
        }
        let mut out: Vec<FolderStats> = by.into_values().collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.folder.cmp(&b.folder)));
        Ok(out)
    }

    // ---- interop ----
    /// Everything about one chat, for [`export`]. `None` if there's no such chat.
    fn export_chat(&self, id: &str) -> Result<Option<ChatExport>> {
        let Some(chat) = self.chat(id)? else { return Ok(None) };
        let messages = self.messages(id)?;
        let grants = self.grants(&GrantScope::Chat(id.to_owned()))?;
        let mut undo = Vec::new();
        for m in &messages {
            if let Some(t) = &m.task_id
                && !undo.iter().any(|(seen, _): &(String, Vec<UndoOp>)| seen == t)
            {
                let ops = self.undo_ops(t)?;
                if !ops.is_empty() {
                    undo.push((t.clone(), ops));
                }
            }
        }
        let compactions = self
            .compactions(id)?
            .into_iter()
            .map(|c| ExportedCompaction { covers: messages.iter().filter(|m| m.id <= c.through).count(), compaction: c })
            .collect();
        let agent_runs = self
            .agent_runs(id)?
            .into_iter()
            .filter_map(|run| Some(ExportedAgentRun { parent: messages.iter().position(|m| m.id == run.parent)?, run }))
            .collect();
        Ok(Some(ChatExport { chat, messages, grants, undo, compactions, agent_runs }))
    }

    /// Recreate a chat exactly (timestamps, flags, steps, grants, undo journal, compactions).
    /// Message and compaction ids in `chat` are ignored; new ones are issued. Fails with [`crate::StoreError::Exists`]
    /// (or a constraint error) if the chat id is taken.
    fn import_chat(&self, chat: &ChatExport) -> Result<()>;
}

/// One chat with everything that belongs to it, backend-neutral.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatExport {
    pub chat: Chat,
    /// In order, each with its steps.
    pub messages: Vec<StoredMessage>,
    /// Tools always allowed in this chat.
    pub grants: Vec<String>,
    /// Undo journals of the chat's tasks, by first appearance.
    pub undo: Vec<(String, Vec<UndoOp>)>,
    /// Context compactions, oldest first.
    pub compactions: Vec<ExportedCompaction>,
    /// Subagent runs, oldest first.
    pub agent_runs: Vec<ExportedAgentRun>,
}

/// A subagent run in a [`ChatExport`]. Its `parent` (and its steps' `message_id`) are the
/// source store's and are ignored on import; `parent` here is the index of the parent
/// message in the export's `messages`.
#[derive(Debug, Clone, PartialEq)]
pub struct ExportedAgentRun {
    pub parent: usize,
    pub run: AgentRun,
}

/// A compaction in a [`ChatExport`]. Its `id` and `through` are the source store's and are
/// ignored on import; `covers` says which messages it stands in for, independent of ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportedCompaction {
    /// How many of the export's `messages`, from the first, the summary stands in for.
    pub covers: usize,
    pub compaction: Compaction,
}

/// What [`export`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportReport {
    pub chats: usize,
    pub messages: usize,
    /// Chats left alone because the destination already had them (ids are global).
    pub skipped: Vec<String>,
    pub global_grants: usize,
    pub compactions: usize,
}

/// Copy every chat (and the global grants) from `from` into `to`; chats `to` already has
/// are skipped, so running it twice is harmless. Undo entries of tasks no message refers to
/// are not copied.
pub fn export(from: &dyn ChatStore, to: &mut dyn ChatStore) -> Result<ExportReport> {
    let mut report = ExportReport::default();
    for tool in from.grants(&GrantScope::Global)? {
        to.grant(&GrantScope::Global, &tool)?;
        report.global_grants += 1;
    }
    let mut after: Option<ChatCursor> = None;
    loop {
        let page = from.list_chats(MAX_PAGE, after.as_ref())?;
        for c in &page.chats {
            if to.chat(&c.id)?.is_some() {
                report.skipped.push(c.id.clone());
                continue;
            }
            let Some(exp) = from.export_chat(&c.id)? else { continue };
            to.import_chat(&exp)?;
            report.chats += 1;
            report.messages += exp.messages.len();
            report.compactions += exp.compactions.len();
        }
        match page.next {
            Some(n) => after = Some(n),
            None => break,
        }
    }
    Ok(report)
}

/// The chats of one folder (see [`ChatStore::folder_stats`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderStats {
    pub folder: PathBuf,
    pub chats: u64,
    /// Latest activity of any of its chats.
    pub updated_at: crate::model::Millis,
}

/// Expand a leading `~/` (or a bare `~`) to the home directory.
pub fn expand_home(p: &Path) -> PathBuf {
    let Ok(rest) = p.strip_prefix("~") else { return p.to_owned() };
    match directories::BaseDirs::new() {
        Some(b) => b.home_dir().join(rest),
        None => p.to_owned(),
    }
}

/// Root folder the folder backend uses for these settings.
pub fn folder_root(settings: &Settings, paths: &Paths) -> PathBuf {
    settings.chats_folder.as_deref().map(expand_home).unwrap_or_else(|| paths.chats_folder())
}

/// Open the backend `settings.storage` selects: `<data>/byob.db`, or the folder store at
/// `settings.chats_folder` (default `<data>/chats-folder`).
pub fn open_backend(settings: &Settings, paths: &Paths) -> Result<Box<dyn ChatStore>> {
    Ok(match settings.storage {
        StorageKind::Sqlite => Box::new(Store::open(paths.db())?),
        StorageKind::Folder => Box::new(FolderStore::open(folder_root(settings, paths))?),
    })
}

impl ChatStore for Store {
    fn kind(&self) -> StorageKind {
        StorageKind::Sqlite
    }
    fn path(&self) -> &Path {
        Store::path(self)
    }
    fn create_chat(&self, id: &str, title: &str, workspace: &Path) -> Result<Chat> {
        Store::create_chat(self, id, title, workspace)
    }
    fn chat(&self, id: &str) -> Result<Option<Chat>> {
        Store::chat(self, id)
    }
    fn list_chats(&self, limit: usize, after: Option<&ChatCursor>) -> Result<ChatPage> {
        Store::list_chats(self, limit, after)
    }
    fn pinned_chats(&self) -> Result<Vec<Chat>> {
        Store::pinned_chats(self)
    }
    fn find_chats(&self, words: &[&str], limit: usize) -> Result<Vec<Chat>> {
        Store::find_chats(self, words, limit)
    }
    fn last_reply(&self, id: &str) -> Result<Option<String>> {
        Store::last_reply(self, id)
    }
    fn rename_chat(&self, id: &str, title: &str) -> Result<()> {
        Store::rename_chat(self, id, title)
    }
    fn set_chat_workspace(&self, id: &str, workspace: &Path) -> Result<()> {
        Store::set_chat_workspace(self, id, workspace)
    }
    fn pin_chat(&self, id: &str, pinned: bool) -> Result<()> {
        Store::pin_chat(self, id, pinned)
    }

    fn archive_chat(&self, id: &str, archived: bool) -> Result<()> {
        Store::archive_chat(self, id, archived)
    }
    fn set_chat_origin(&self, id: &str, origin: Option<&str>) -> Result<()> {
        Store::set_chat_origin(self, id, origin)
    }
    fn delete_chat(&self, id: &str) -> Result<Vec<String>> {
        Store::delete_chat(self, id)
    }
    fn append_message(&self, chat_id: &str, m: &NewMessage) -> Result<MessageId> {
        Store::append_message(self, chat_id, m)
    }
    fn append_message_text(&self, id: MessageId, content: &str, reasoning: &str) -> Result<()> {
        Store::append_message_text(self, id, content, reasoning)
    }
    fn update_message(&self, id: MessageId, content: &str, reasoning: &str, done: bool) -> Result<()> {
        Store::update_message(self, id, content, reasoning, done)
    }
    fn finish_message(&self, id: MessageId, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()> {
        Store::finish_message(self, id, error, stats)
    }
    fn set_message_undone(&self, id: MessageId, undone: bool) -> Result<()> {
        Store::set_message_undone(self, id, undone)
    }
    fn set_message_feedback(&self, id: MessageId, feedback: Option<&str>) -> Result<()> {
        Store::set_message_feedback(self, id, feedback)
    }
    fn finish_interrupted(&self, error: &str) -> Result<usize> {
        Store::finish_interrupted(self, error)
    }
    fn message(&self, id: MessageId) -> Result<Option<StoredMessage>> {
        Store::message(self, id)
    }
    fn messages(&self, chat_id: &str) -> Result<Vec<StoredMessage>> {
        Store::messages(self, chat_id)
    }
    fn user_wrote_after(&self, chat_id: &str, after: MessageId) -> Result<bool> {
        Store::user_wrote_after(self, chat_id, after)
    }
    fn delete_messages_from(&self, chat_id: &str, from: MessageId) -> Result<usize> {
        Store::delete_messages_from(self, chat_id, from)
    }
    fn add_step(&self, message_id: MessageId, step: &NewStep) -> Result<i64> {
        Store::add_step(self, message_id, step)
    }
    fn finish_step(&self, message_id: MessageId, seq: i64, result: &StepResult) -> Result<()> {
        Store::finish_step(self, message_id, seq, result)
    }
    fn steps(&self, message_id: MessageId) -> Result<Vec<Step>> {
        Store::steps(self, message_id)
    }
    fn delete_steps(&self, message_id: MessageId) -> Result<usize> {
        Store::delete_steps(self, message_id)
    }
    fn add_compaction(&self, chat_id: &str, c: &NewCompaction) -> Result<Compaction> {
        Store::add_compaction(self, chat_id, c)
    }
    fn compactions(&self, chat_id: &str) -> Result<Vec<Compaction>> {
        Store::compactions(self, chat_id)
    }
    fn add_agent_run(&self, chat_id: &str, run: &NewAgentRun) -> Result<()> {
        Store::add_agent_run(self, chat_id, run)
    }
    fn append_agent_text(&self, chat_id: &str, run_id: &str, content: &str, reasoning: &str) -> Result<()> {
        Store::append_agent_text(self, chat_id, run_id, content, reasoning)
    }
    fn add_agent_step(&self, chat_id: &str, run_id: &str, step: &NewStep) -> Result<i64> {
        Store::add_agent_step(self, chat_id, run_id, step)
    }
    fn finish_agent_step(&self, chat_id: &str, run_id: &str, seq: i64, result: &StepResult) -> Result<()> {
        Store::finish_agent_step(self, chat_id, run_id, seq, result)
    }
    fn finish_agent_run(&self, chat_id: &str, run_id: &str, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()> {
        Store::finish_agent_run(self, chat_id, run_id, error, stats)
    }
    fn agent_runs(&self, chat_id: &str) -> Result<Vec<AgentRun>> {
        Store::agent_runs(self, chat_id)
    }
    fn grant(&self, scope: &GrantScope, tool: &str) -> Result<()> {
        Store::grant(self, scope, tool)
    }
    fn revoke(&self, scope: &GrantScope, tool: &str) -> Result<bool> {
        Store::revoke(self, scope, tool)
    }
    fn is_allowed(&self, chat_id: &str, tool: &str) -> Result<bool> {
        Store::is_allowed(self, chat_id, tool)
    }
    fn grants(&self, scope: &GrantScope) -> Result<Vec<String>> {
        Store::grants(self, scope)
    }
    fn add_undo_op(&self, task_id: &str, op: &UndoOp) -> Result<i64> {
        Store::add_undo_op(self, task_id, op)
    }
    fn undo_ops(&self, task_id: &str) -> Result<Vec<UndoOp>> {
        Store::undo_ops(self, task_id)
    }
    fn delete_undo_ops(&self, task_id: &str) -> Result<usize> {
        Store::delete_undo_ops(self, task_id)
    }
    fn import_chat(&self, chat: &ChatExport) -> Result<()> {
        Store::import_chat(self, chat)
    }
}
