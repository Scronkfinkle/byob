//! [`Incognito`]: a [`ChatStore`] in front of the real one that keeps incognito chats in
//! memory only.
//!
//! An incognito chat is made with [`Incognito::create_incognito_chat`]; from then on
//! everything about it (messages, steps, compactions, subagent runs, its grants, the undo
//! journal of its replies) goes to a private in-memory SQLite database that never touches the
//! disk, and nothing of it reaches the store underneath. Everything else passes through.
//!
//! Listing and searching (`list_chats`, `pinned_chats`, `find_chats`, `folder_stats`, export)
//! see only the store underneath: incognito chats are in no list or search, and
//! [`Incognito::incognito_chats`] lists them for whoever shows them. Deleting one forgets
//! it for good; dropping the store forgets them all.
//!
//! Message ids are routed by number: the in-memory database numbers its messages from
//! [`MEMORY_IDS`], far above any id the SQLite or folder backends issue.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use crate::backend::ChatStore;
use crate::error::Result;
use crate::model::{
    AgentRun, Chat, ChatCursor, ChatPage, Compaction, GrantScope, MessageId, MessageStats, NewAgentRun, NewCompaction, NewMessage, NewStep, Step, StepResult,
    StoredMessage, UndoOp,
};
use crate::settings::StorageKind;
use crate::store::{MAX_PAGE, Store};

/// The first message id of incognito chats (2^62).
pub const MEMORY_IDS: i64 = 1 << 62;

/// The store underneath, with incognito chats in memory beside it.
pub struct Incognito {
    disk: Box<dyn ChatStore>,
    memory: Store,
    /// Ids of the incognito chats, and of their replies' tasks (undo journals).
    chats: Mutex<BTreeSet<String>>,
    tasks: Mutex<BTreeSet<String>>,
}

impl Incognito {
    /// Put an in-memory store for incognito chats in front of `disk`.
    pub fn new(disk: Box<dyn ChatStore>) -> Result<Self> {
        Ok(Self { disk, memory: Store::open_in_memory_from(MEMORY_IDS)?, chats: Mutex::default(), tasks: Mutex::default() })
    }

    /// Create an incognito chat: in memory only, never listed with the others.
    pub fn create_incognito_chat(&self, id: &str, title: &str, workspace: &Path) -> Result<Chat> {
        if self.disk.chat(id)?.is_some() {
            return Err(crate::StoreError::Exists(format!("chat {id}")));
        }
        let chat = self.memory.create_chat(id, title, workspace)?;
        self.chats.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned());
        Ok(chat)
    }

    /// Whether `id` is an incognito chat (one that is still there).
    pub fn is_incognito(&self, id: &str) -> bool {
        self.chats.lock().unwrap_or_else(PoisonError::into_inner).contains(id)
    }

    /// The incognito chats, most recently active first.
    pub fn incognito_chats(&self) -> Result<Vec<Chat>> {
        Ok(self.memory.list_chats(MAX_PAGE, None)?.chats)
    }

    fn by_chat(&self, id: &str) -> &dyn ChatStore {
        if self.is_incognito(id) { &self.memory } else { self.disk.as_ref() }
    }

    fn by_message(&self, id: MessageId) -> &dyn ChatStore {
        if id.0 >= MEMORY_IDS { &self.memory } else { self.disk.as_ref() }
    }

    fn by_task(&self, task: &str) -> &dyn ChatStore {
        if self.tasks.lock().unwrap_or_else(PoisonError::into_inner).contains(task) { &self.memory } else { self.disk.as_ref() }
    }

    fn by_scope(&self, scope: &GrantScope) -> &dyn ChatStore {
        match scope {
            GrantScope::Chat(id) => self.by_chat(id),
            GrantScope::Global => self.disk.as_ref(),
        }
    }
}

impl ChatStore for Incognito {
    fn kind(&self) -> StorageKind {
        self.disk.kind()
    }
    fn path(&self) -> &Path {
        self.disk.path()
    }
    fn create_chat(&self, id: &str, title: &str, workspace: &Path) -> Result<Chat> {
        if self.is_incognito(id) {
            return Err(crate::StoreError::Exists(format!("chat {id}")));
        }
        self.disk.create_chat(id, title, workspace)
    }
    fn chat(&self, id: &str) -> Result<Option<Chat>> {
        self.by_chat(id).chat(id)
    }
    fn list_chats(&self, limit: usize, after: Option<&ChatCursor>) -> Result<ChatPage> {
        self.disk.list_chats(limit, after)
    }
    fn pinned_chats(&self) -> Result<Vec<Chat>> {
        self.disk.pinned_chats()
    }
    fn find_chats(&self, words: &[&str], limit: usize) -> Result<Vec<Chat>> {
        self.disk.find_chats(words, limit)
    }
    fn last_reply(&self, id: &str) -> Result<Option<String>> {
        self.by_chat(id).last_reply(id)
    }
    fn rename_chat(&self, id: &str, title: &str) -> Result<()> {
        self.by_chat(id).rename_chat(id, title)
    }
    fn set_chat_workspace(&self, id: &str, workspace: &Path) -> Result<()> {
        self.by_chat(id).set_chat_workspace(id, workspace)
    }
    fn pin_chat(&self, id: &str, pinned: bool) -> Result<()> {
        self.by_chat(id).pin_chat(id, pinned)
    }
    fn archive_chat(&self, id: &str, archived: bool) -> Result<()> {
        self.by_chat(id).archive_chat(id, archived)
    }
    fn set_chat_origin(&self, id: &str, origin: Option<&str>) -> Result<()> {
        self.by_chat(id).set_chat_origin(id, origin)
    }
    fn delete_chat(&self, id: &str) -> Result<Vec<String>> {
        if !self.is_incognito(id) {
            return self.disk.delete_chat(id);
        }
        let tasks = self.memory.delete_chat(id)?;
        for t in &tasks {
            self.memory.delete_undo_ops(t)?;
        }
        self.chats.lock().unwrap_or_else(PoisonError::into_inner).remove(id);
        let mut known = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        for t in &tasks {
            known.remove(t);
        }
        Ok(tasks)
    }
    fn append_message(&self, chat_id: &str, m: &NewMessage) -> Result<MessageId> {
        if !self.is_incognito(chat_id) {
            return self.disk.append_message(chat_id, m);
        }
        if let Some(t) = &m.task_id {
            self.tasks.lock().unwrap_or_else(PoisonError::into_inner).insert(t.clone());
        }
        self.memory.append_message(chat_id, m)
    }
    fn append_message_text(&self, id: MessageId, content: &str, reasoning: &str) -> Result<()> {
        self.by_message(id).append_message_text(id, content, reasoning)
    }
    fn update_message(&self, id: MessageId, content: &str, reasoning: &str, done: bool) -> Result<()> {
        self.by_message(id).update_message(id, content, reasoning, done)
    }
    fn finish_message(&self, id: MessageId, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()> {
        self.by_message(id).finish_message(id, error, stats)
    }
    fn set_message_undone(&self, id: MessageId, undone: bool) -> Result<()> {
        self.by_message(id).set_message_undone(id, undone)
    }
    fn set_model_content(&self, id: MessageId, model: Option<&str>) -> Result<()> {
        self.by_message(id).set_model_content(id, model)
    }
    fn finish_interrupted(&self, error: &str) -> Result<usize> {
        self.disk.finish_interrupted(error)
    }
    fn message(&self, id: MessageId) -> Result<Option<StoredMessage>> {
        self.by_message(id).message(id)
    }
    fn messages(&self, chat_id: &str) -> Result<Vec<StoredMessage>> {
        self.by_chat(chat_id).messages(chat_id)
    }
    fn delete_messages_from(&self, chat_id: &str, from: MessageId) -> Result<usize> {
        self.by_chat(chat_id).delete_messages_from(chat_id, from)
    }
    fn add_step(&self, message_id: MessageId, step: &NewStep) -> Result<i64> {
        self.by_message(message_id).add_step(message_id, step)
    }
    fn finish_step(&self, message_id: MessageId, seq: i64, result: &StepResult) -> Result<()> {
        self.by_message(message_id).finish_step(message_id, seq, result)
    }
    fn steps(&self, message_id: MessageId) -> Result<Vec<Step>> {
        self.by_message(message_id).steps(message_id)
    }
    fn delete_steps(&self, message_id: MessageId) -> Result<usize> {
        self.by_message(message_id).delete_steps(message_id)
    }
    fn add_compaction(&self, chat_id: &str, c: &NewCompaction) -> Result<Compaction> {
        self.by_chat(chat_id).add_compaction(chat_id, c)
    }
    fn compactions(&self, chat_id: &str) -> Result<Vec<Compaction>> {
        self.by_chat(chat_id).compactions(chat_id)
    }
    fn add_agent_run(&self, chat_id: &str, run: &NewAgentRun) -> Result<()> {
        self.by_chat(chat_id).add_agent_run(chat_id, run)
    }
    fn append_agent_text(&self, chat_id: &str, run_id: &str, content: &str, reasoning: &str) -> Result<()> {
        self.by_chat(chat_id).append_agent_text(chat_id, run_id, content, reasoning)
    }
    fn add_agent_step(&self, chat_id: &str, run_id: &str, step: &NewStep) -> Result<i64> {
        self.by_chat(chat_id).add_agent_step(chat_id, run_id, step)
    }
    fn finish_agent_step(&self, chat_id: &str, run_id: &str, seq: i64, result: &StepResult) -> Result<()> {
        self.by_chat(chat_id).finish_agent_step(chat_id, run_id, seq, result)
    }
    fn finish_agent_run(&self, chat_id: &str, run_id: &str, error: Option<&str>, stats: Option<&MessageStats>) -> Result<()> {
        self.by_chat(chat_id).finish_agent_run(chat_id, run_id, error, stats)
    }
    fn agent_runs(&self, chat_id: &str) -> Result<Vec<AgentRun>> {
        self.by_chat(chat_id).agent_runs(chat_id)
    }
    fn grant(&self, scope: &GrantScope, tool: &str) -> Result<()> {
        self.by_scope(scope).grant(scope, tool)
    }
    fn revoke(&self, scope: &GrantScope, tool: &str) -> Result<bool> {
        self.by_scope(scope).revoke(scope, tool)
    }
    fn is_allowed(&self, chat_id: &str, tool: &str) -> Result<bool> {
        if !self.is_incognito(chat_id) {
            return self.disk.is_allowed(chat_id, tool);
        }
        // Its own grants, and what the user always allows everywhere.
        Ok(self.memory.is_allowed(chat_id, tool)? || self.disk.grants(&GrantScope::Global)?.iter().any(|t| t == tool))
    }
    fn grants(&self, scope: &GrantScope) -> Result<Vec<String>> {
        self.by_scope(scope).grants(scope)
    }
    fn add_undo_op(&self, task_id: &str, op: &UndoOp) -> Result<i64> {
        self.by_task(task_id).add_undo_op(task_id, op)
    }
    fn undo_ops(&self, task_id: &str) -> Result<Vec<UndoOp>> {
        self.by_task(task_id).undo_ops(task_id)
    }
    fn delete_undo_ops(&self, task_id: &str) -> Result<usize> {
        self.by_task(task_id).delete_undo_ops(task_id)
    }
    fn import_chat(&self, chat: &crate::backend::ChatExport) -> Result<()> {
        self.disk.import_chat(chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Role;

    fn on_disk() -> (tempfile::TempDir, Incognito) {
        let dir = tempfile::tempdir().unwrap();
        let disk = Store::open(dir.path().join("byob.db")).unwrap();
        (dir, Incognito::new(Box::new(disk)).unwrap())
    }

    #[test]
    fn incognito_chats_stay_in_memory_and_out_of_every_list() {
        let (dir, s) = on_disk();
        s.create_chat("kept", "Kept", Path::new("/w")).unwrap();
        let kept = s.append_message("kept", &NewMessage::user("on disk")).unwrap();
        s.create_incognito_chat("secret", "Secret", Path::new("/tmp/x")).unwrap();
        let task = "task-secret".to_owned();
        let user = s.append_message("secret", &NewMessage::user("whisper about the zebra")).unwrap();
        let reply = s.append_message("secret", &NewMessage::assistant_streaming(Some(task.clone()))).unwrap();
        assert!(user.0 >= MEMORY_IDS && kept.0 < MEMORY_IDS);
        s.append_message_text(reply, "the zebra answer", "").unwrap();
        s.finish_message(reply, None, None).unwrap();
        let seq = s
            .add_step(reply, &NewStep { tool: "write_file".into(), title: "w".into(), access: crate::StepAccess::Write, args: serde_json::json!({}) })
            .unwrap();
        s.finish_step(reply, seq, &StepResult { output: "zebra.txt".into(), ..Default::default() }).unwrap();
        s.add_undo_op(&task, &UndoOp::Created { path: "/tmp/x/zebra.txt".into() }).unwrap();
        s.grant(&GrantScope::Chat("secret".into()), "write_file").unwrap();
        s.grant(&GrantScope::Global, "read_file").unwrap();
        assert!(s.is_allowed("secret", "write_file").unwrap() && s.is_allowed("secret", "read_file").unwrap());
        assert!(!s.is_allowed("kept", "write_file").unwrap());

        let texts: Vec<String> = s.messages("secret").unwrap().into_iter().map(|m| m.content).collect();
        assert_eq!(texts, ["whisper about the zebra", "the zebra answer"]);
        assert_eq!(s.messages("secret").unwrap()[1].role, Role::Assistant);
        assert_eq!(s.undo_ops(&task).unwrap().len(), 1);
        let listed: Vec<String> = s.list_chats(MAX_PAGE, None).unwrap().chats.into_iter().map(|c| c.id).collect();
        assert_eq!(listed, ["kept"]);
        assert!(s.find_chats(&["zebra"], 10).unwrap().is_empty());
        assert!(s.folder_stats().unwrap().iter().all(|f| f.folder != Path::new("/tmp/x")));
        assert_eq!(s.incognito_chats().unwrap().len(), 1);

        // Nothing of it reached the database file.
        let disk = Store::open(dir.path().join("byob.db")).unwrap();
        assert!(disk.chat("secret").unwrap().is_none() && disk.undo_ops(&task).unwrap().is_empty());
        assert_eq!(disk.grants(&GrantScope::Chat("secret".into())).unwrap(), Vec::<String>::new());
        let raw = std::fs::read(dir.path().join("byob.db")).unwrap();
        assert!(!raw.windows(5).any(|w| w == b"zebra"), "no trace in the file");

        // Deleted: gone, with its journal.
        s.delete_chat("secret").unwrap();
        assert!(!s.is_incognito("secret") && s.chat("secret").unwrap().is_none());
        assert!(s.undo_ops(&task).unwrap().is_empty() && s.incognito_chats().unwrap().is_empty());
        assert!(s.create_chat("kept", "again", Path::new("/w")).is_err());
    }
}
