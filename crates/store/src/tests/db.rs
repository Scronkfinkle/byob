use std::path::Path;

use rusqlite::Connection;
use serde_json::json;

use super::TempDir;
use crate::schema;
use crate::*;

fn mem() -> Store {
    Store::open_in_memory().unwrap()
}

fn chat(s: &Store, id: &str) -> Chat {
    s.create_chat(id, "New chat", Path::new("/work")).unwrap()
}

#[test]
fn store_is_send() {
    fn send<T: Send>() {}
    send::<Store>();
}

#[test]
fn open_creates_wal_db_at_latest_version() {
    let dir = TempDir::new();
    let path = dir.path().join("nested/byob.db");
    let s = Store::open(&path).unwrap();
    assert!(path.exists());
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let mode: String = s.conn.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "wal");
    let fk: bool = s.conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
    assert!(fk);
    s.close().unwrap();
    // Reopening an up-to-date database is a no-op.
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
}

#[test]
fn corrupt_file_is_a_clear_error() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    std::fs::write(&path, b"this is definitely not a sqlite database, just some text that is long enough").unwrap();
    let err = Store::open(&path).unwrap_err();
    assert!(matches!(err, StoreError::Corrupt { .. }), "{err:?}");
    assert!(err.is_corrupt());
    assert!(err.to_string().contains("corrupt"), "{err}");
}

#[test]
fn truncated_database_is_an_error_not_a_panic() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let s = Store::open(&path).unwrap();
        chat(&s, "a");
        s.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        s.close().unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    // Keep the header but scramble every page after it.
    let mut broken = bytes.clone();
    for b in broken.iter_mut().skip(100) {
        *b = 0xA5;
    }
    std::fs::write(&path, &broken).unwrap();
    // Whatever SQLite makes of this, it must come back as an error (or, at worst, an
    // empty-looking database), never a panic.
    match Store::open(&path) {
        Ok(s) => {
            let _ = s.list_chats(10, None);
        }
        Err(e) => assert!(e.is_corrupt() || matches!(e, StoreError::Sqlite(_)), "{e:?}"),
    }
}

#[test]
fn newer_schema_is_refused_without_touching_it() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        c.pragma_update(None, "user_version", 99).unwrap();
    }
    let err = Store::open(&path).unwrap_err();
    assert!(matches!(err, StoreError::TooNew { found: 99, .. }), "{err:?}");
    let c = Connection::open(&path).unwrap();
    assert_eq!(schema::version(&c).unwrap(), 99);
    let mode: String = c.query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
    assert_eq!(mode, "delete", "must not switch a too-new db to WAL");
}

#[test]
fn migrates_v1_to_latest_keeping_data() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 1).unwrap();
        assert_eq!(schema::version(&c).unwrap(), 1);
        c.execute_batch(
            "INSERT INTO chats VALUES ('old', 'Old chat', '/w', 1, 2);
             INSERT INTO messages (chat_id, role, content, task_id, created_at) VALUES ('old', 'user', 'hi', NULL, 1);
             INSERT INTO messages (chat_id, role, content, task_id, created_at) VALUES ('old', 'assistant', 'hello', 't1', 2);
             INSERT INTO undo_ops VALUES ('t1', 1, '{\"type\":\"created\",\"path\":\"/w/a.txt\"}');",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let c = s.chat("old").unwrap().unwrap();
    assert_eq!((c.title.as_str(), c.updated_at, c.pinned_at), ("Old chat", 2, None));
    let msgs = s.messages("old").unwrap();
    assert_eq!(msgs.len(), 2);
    assert!(msgs.iter().all(|m| m.done && m.reasoning.is_empty() && m.error.is_none() && m.stats.is_none() && !m.undone));
    assert_eq!(msgs[1].task_id.as_deref(), Some("t1"));
    assert_eq!(s.undo_ops("t1").unwrap(), vec![UndoOp::Created { path: "/w/a.txt".into() }]);
    // v2 features work on migrated rows.
    s.add_step(msgs[1].id, &NewStep { tool: "read".into(), title: "Read".into(), access: StepAccess::Read, args: json!({}) }).unwrap();
    s.grant(&GrantScope::Chat("old".into()), "read").unwrap();
    s.pin_chat("old", true).unwrap();
}

#[test]
fn migrates_v7_messages_to_having_no_attachments() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 7).unwrap();
        c.execute_batch(
            "INSERT INTO chats (id, title, workspace, created_at, updated_at) VALUES ('old', 'Old chat', '/w', 1, 2);
             INSERT INTO messages (chat_id, role, content, created_at) VALUES ('old', 'user', 'look at this', 1);",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let msgs = s.messages("old").unwrap();
    assert_eq!((msgs[0].content.as_str(), msgs[0].attachments.len()), ("look at this", 0));
    // New messages on the migrated database keep theirs.
    let a = vec![Attachment { path: "uploads/shot.png".into(), size: 42, preview: None }];
    let id = s.append_message("old", &NewMessage { attachments: a.clone(), ..NewMessage::user("and this") }).unwrap();
    assert_eq!(s.message(id).unwrap().unwrap().attachments, a);
}

#[test]
fn migrates_v8_messages_to_having_no_model_content() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 8).unwrap();
        c.execute_batch(
            "INSERT INTO chats (id, title, workspace, created_at, updated_at) VALUES ('old', 'Old chat', '/w', 1, 2);
             INSERT INTO messages (chat_id, role, content, created_at) VALUES ('old', 'user', '/haiku', 1);",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    assert_eq!(s.messages("old").unwrap()[0].model_content, None);
    let id = s.append_message("old", &NewMessage { model_content: Some("Write a haiku.".into()), ..NewMessage::user("/haiku") }).unwrap();
    assert_eq!(s.message(id).unwrap().unwrap().model_content.as_deref(), Some("Write a haiku."));
}

#[test]
fn migrates_v9_messages_to_having_no_actor() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 9).unwrap();
        c.execute_batch(
            "INSERT INTO chats (id, title, workspace, created_at, updated_at) VALUES ('old', 'Old chat', '/w', 1, 2);
             INSERT INTO messages (chat_id, role, content, created_at) VALUES ('old', 'user', 'hi', 1);
             INSERT INTO messages (chat_id, role, content, created_at) VALUES ('old', 'assistant', 'hello', 2);",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    assert!(s.messages("old").unwrap().iter().all(|m| m.actor.is_none()), "older rows are nobody's");
    assert!(s.messages("old").unwrap().iter().all(|m| m.feedback.is_none()), "nor have a thumb");
    let id = s.append_message("old", &NewMessage { actor: Some("wren".into()), ..NewMessage::assistant_streaming(None) }).unwrap();
    assert_eq!(s.message(id).unwrap().unwrap().actor.as_deref(), Some("wren"));
}

/// A v10 database (companions' `actor`) gets `feedback`: none on older rows; a thumb is
/// kept and taken back.
#[test]
fn migrates_v10_messages_to_having_no_thumb() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 10).unwrap();
        c.execute_batch(
            "INSERT INTO chats (id, title, workspace, created_at, updated_at) VALUES ('old', 'Old chat', '/w', 1, 2);
             INSERT INTO messages (chat_id, role, content, created_at, actor) VALUES ('old', 'assistant', 'hello', 2, 'wren');",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), 11);
    let m = s.messages("old").unwrap().remove(0);
    assert_eq!((m.actor.as_deref(), m.feedback), (Some("wren"), None));
    s.set_message_feedback(m.id, Some("down")).unwrap();
    assert_eq!(s.message(m.id).unwrap().unwrap().feedback.as_deref(), Some("down"));
    s.set_message_feedback(m.id, None).unwrap();
    assert_eq!(s.message(m.id).unwrap().unwrap().feedback, None);
}

/// A database a newer build made (v12, one past this build's) is refused, not opened.
#[test]
fn a_v12_database_is_refused() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 11).unwrap();
        c.pragma_update(None, "user_version", 12).unwrap();
    }
    let err = Store::open(&path).unwrap_err();
    assert!(matches!(err, StoreError::TooNew { found: 12, supported: 11 }), "{err:?}");
}

#[test]
fn damaged_attachments_read_as_none_and_lists_are_bounded() {
    let s = mem();
    chat(&s, "c");
    let id = s.append_message("c", &NewMessage::user("hi")).unwrap();
    for bad in ["not json", "{\"path\":1}", "[{\"size\":3}]"] {
        s.conn.execute("UPDATE messages SET attachments = ?2 WHERE id = ?1", rusqlite::params![id.0, bad]).unwrap();
        assert!(s.message(id).unwrap().unwrap().attachments.is_empty(), "{bad}");
    }
    let many: Vec<Attachment> = (0..100).map(|i| Attachment { path: format!("uploads/{i}.png"), size: 1, preview: None }).collect();
    let mut with_junk = many.clone();
    with_junk.insert(0, Attachment { path: String::new(), size: 0, preview: None });
    with_junk.insert(1, Attachment { path: "x".repeat(10_000), size: 0, preview: None });
    s.conn.execute("UPDATE messages SET attachments = ?2 WHERE id = ?1", rusqlite::params![id.0, serde_json::to_string(&with_junk).unwrap()]).unwrap();
    assert_eq!(s.message(id).unwrap().unwrap().attachments, many[..MAX_STORED_ATTACHMENTS].to_vec());
}

#[test]
fn compactions_round_trip_and_follow_their_messages() {
    let s = mem();
    chat(&s, "c");
    chat(&s, "other");
    let ids: Vec<_> = (0..4).map(|i| s.append_message("c", &NewMessage::user(format!("m{i}"))).unwrap()).collect();
    assert!(s.compactions("c").unwrap().is_empty());
    let new = |through: MessageId, summary: &str| NewCompaction {
        through,
        summary: summary.into(),
        tokens_before: 182_000,
        tokens_after: 9_000,
        prompt_tokens: 150_000,
        completion_tokens: 2_000,
        focus: Some("the CSV".into()),
        manual: true,
    };
    let first = s.add_compaction("c", &new(ids[1], "first")).unwrap();
    let second = s.add_compaction("c", &new(ids[3], &"x".repeat(compactions::MAX_SUMMARY + 10))).unwrap();
    assert!(second.summary.len() < compactions::MAX_SUMMARY + 100 && second.summary.contains("not saved"));
    let all = s.compactions("c").unwrap();
    assert_eq!(all, vec![first.clone(), second]);
    assert_eq!((all[0].through, all[0].tokens_before, all[0].focus.as_deref(), all[0].manual), (ids[1], 182_000, Some("the CSV"), true));
    assert!(s.compactions("other").unwrap().is_empty());
    assert!(matches!(s.add_compaction("nope", &new(ids[0], "x")), Err(StoreError::NotFound(_))));
    // Editing history from m2 on drops the compaction that covered m3, keeps the earlier one.
    s.delete_messages_from("c", ids[2]).unwrap();
    assert_eq!(s.compactions("c").unwrap(), vec![first]);
    // Deleting the chat deletes its compactions.
    s.delete_chat("c").unwrap();
    assert!(s.compactions("c").unwrap().is_empty());
}

#[test]
fn damaged_json_columns_degrade_gracefully() {
    let s = mem();
    chat(&s, "c");
    let a = s.append_message("c", &NewMessage::assistant_streaming(None)).unwrap();
    s.add_step(a, &NewStep { tool: "t".into(), title: "t".into(), access: StepAccess::Read, args: json!(null) }).unwrap();
    s.finish_step(a, 1, &StepResult::default()).unwrap();
    s.conn.execute("UPDATE messages SET stats = '{not json' WHERE id = ?1", [a.0]).unwrap();
    s.conn.execute("UPDATE steps SET changes = 'garbage', args = 'raw text' WHERE message_id = ?1", [a.0]).unwrap();
    let m = s.message(a).unwrap().unwrap();
    assert_eq!(m.stats, None);
    assert_eq!(m.steps[0].args, json!("raw text"));
    assert!(m.steps[0].result.as_ref().unwrap().changes.is_empty());

    // Unknown enum text is an error, not a guess.
    s.conn.execute("UPDATE steps SET access = 'teleport' WHERE message_id = ?1", [a.0]).unwrap();
    assert!(matches!(s.steps(a), Err(StoreError::BadValue { column: "steps.access", .. })));
    s.conn.execute("UPDATE messages SET role = 'wizard' WHERE id = ?1", [a.0]).unwrap();
    assert!(matches!(s.messages("c"), Err(StoreError::BadValue { column: "messages.role", .. })));
}

#[test]
fn undo_journal() {
    let s = mem();
    let ops = vec![
        UndoOp::Created { path: "/w/new.txt".into() },
        UndoOp::Replaced { path: "/w/a.txt".into(), backup: "/undo/t/1-a.txt".into() },
        UndoOp::Moved { from: "/w/b".into(), to: "/w/c".into() },
        UndoOp::Deleted { path: "/w/huge.bin".into(), backup: None },
    ];
    for (i, op) in ops.iter().enumerate() {
        assert_eq!(s.add_undo_op("t", op).unwrap(), i as i64 + 1);
    }
    s.add_undo_op("other", &ops[0]).unwrap();
    assert_eq!(s.undo_ops("t").unwrap(), ops);
    assert!(s.undo_ops("missing").unwrap().is_empty());

    s.conn.execute("UPDATE undo_ops SET op = '{\"type\":\"exploded\"}' WHERE task_id = 'other'", []).unwrap();
    assert!(matches!(s.undo_ops("other"), Err(StoreError::BadValue { column: "undo_ops.op", .. })));

    assert_eq!(s.delete_undo_ops("t").unwrap(), 4);
    assert!(s.undo_ops("t").unwrap().is_empty());
}

#[test]
fn two_connections_see_each_other_and_both_write() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    let a = Store::open(&path).unwrap();
    let b = Store::open(&path).unwrap();
    chat(&a, "from-a");
    assert!(b.chat("from-a").unwrap().is_some(), "b sees a's committed write");

    chat(&a, "x");
    chat(&a, "y");
    let threads: Vec<_> = [(a, "x"), (b, "y")]
        .into_iter()
        .map(|(s, c)| {
            std::thread::spawn(move || {
                for i in 0..100 {
                    let id = s.append_message(c, &NewMessage::assistant_streaming(Some(format!("{c}-{i}")))).unwrap();
                    s.append_message_text(id, "tok", "").unwrap();
                    s.add_step(id, &NewStep { tool: "t".into(), title: "t".into(), access: StepAccess::Read, args: json!({}) }).unwrap();
                    s.add_undo_op(&format!("{c}-{i}"), &UndoOp::Created { path: "/p".into() }).unwrap();
                    s.finish_message(id, None, None).unwrap();
                }
                s
            })
        })
        .collect();
    let stores: Vec<Store> = threads.into_iter().map(|t| t.join().unwrap()).collect();
    for s in &stores {
        assert_eq!(s.messages("x").unwrap().len(), 100);
        assert_eq!(s.messages("y").unwrap().len(), 100);
    }
}

/// Deleting is permanent: the chat's text doesn't linger in the database's free pages or
/// its write-ahead log (SQLite keeps both by default).
#[test]
fn a_deleted_chat_leaves_no_text_on_disk() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    let s = Store::open(&path).unwrap();
    chat(&s, "keep");
    s.append_message("keep", &NewMessage::user("ordinary words")).unwrap();
    chat(&s, "gone");
    let secret = "zebra-quartz-".repeat(400);
    s.append_message("gone", &NewMessage::user(&secret)).unwrap();
    s.delete_chat("gone").unwrap();
    let on_disk = |name: &str| std::fs::read(dir.path().join(name)).unwrap_or_default();
    for file in ["byob.db", "byob.db-wal"] {
        let bytes = on_disk(file);
        assert!(!bytes.windows(13).any(|w| w == b"zebra-quartz-"), "{file} still holds the deleted chat's text");
    }
    assert!(s.chat("keep").unwrap().is_some());
}

/// A database written by 0.3.11 (schema v6, no `origin`) opens with its chats unchanged and
/// no origins, and origins can be set on them.
#[test]
fn migrates_v6_to_latest_with_no_origins() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 6).unwrap();
        c.execute_batch("INSERT INTO chats (id, title, workspace, created_at, updated_at, archived_at) VALUES ('a', 'Old', '/w', 1, 2, 3);").unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let a = s.chat("a").unwrap().unwrap();
    assert_eq!((a.title.as_str(), a.archived_at, a.origin), ("Old", Some(3), None));
    s.set_chat_origin("a", Some("r")).unwrap();
    drop(s);
    assert_eq!(Store::open(&path).unwrap().chat("a").unwrap().unwrap().origin.as_deref(), Some("r"));
}

/// A database written by 0.3.10 (schema v5, no `archived_at`) opens, keeps its chats as
/// they were (a pinned one stays pinned, none archived), and archiving works on them.
#[test]
fn migrates_v5_to_latest_keeping_pins_and_archiving_works() {
    let dir = TempDir::new();
    let path = dir.path().join("byob.db");
    {
        let c = Connection::open(&path).unwrap();
        schema::migrate_to(&c, 5).unwrap();
        c.execute_batch(
            "INSERT INTO chats (id, title, workspace, created_at, updated_at, pinned_at) VALUES ('p', 'Pinned', '/w', 1, 5, 4);
             INSERT INTO chats (id, title, workspace, created_at, updated_at, pinned_at) VALUES ('q', 'Plain', '/w', 2, 3, NULL);
             INSERT INTO messages (chat_id, role, content, task_id, created_at) VALUES ('p', 'user', 'hi', NULL, 1);",
        )
        .unwrap();
    }
    let s = Store::open(&path).unwrap();
    assert_eq!(s.schema_version().unwrap(), SCHEMA_VERSION);
    let p = s.chat("p").unwrap().unwrap();
    assert_eq!((p.title.as_str(), p.updated_at, p.pinned_at, p.archived_at), ("Pinned", 5, Some(4), None));
    assert_eq!(s.pinned_chats().unwrap().len(), 1);
    assert_eq!(s.list_chats(10, None).unwrap().chats.len(), 2);
    assert_eq!(s.messages("p").unwrap().len(), 1);
    s.archive_chat("q", true).unwrap();
    drop(s);
    let s = Store::open(&path).unwrap();
    assert!(s.chat("q").unwrap().unwrap().archived_at.is_some(), "archiving is kept across a reopen");
}

#[test]
fn find_chats_matches_titles_before_messages_and_skips_archived() {
    let s = mem();
    let looms = s.create_chat("a", "Loom deals", Path::new("/work")).unwrap();
    s.append_message(&looms.id, &NewMessage::user("any 8-shaft looms on sale?")).unwrap();
    s.create_chat("b", "Weekend", Path::new("/work")).unwrap();
    s.append_message("b", &NewMessage::user("I saw a LOOM at the fair")).unwrap();
    s.create_chat("c", "Old loom notes", Path::new("/work")).unwrap();
    s.archive_chat("c", true).unwrap();
    s.create_chat("d", "Taxes", Path::new("/work")).unwrap();
    let ids = |words: &[&str]| s.find_chats(words, 10).unwrap().into_iter().map(|c| c.id).collect::<Vec<_>>();
    assert_eq!(ids(&["loom"]), ["a", "b"], "the title first, any case, not archived");
    assert_eq!(ids(&["Shaft", "fair"]), ["b", "a"], "ties go to the most recent");
    assert!(ids(&["nothing"]).is_empty() && ids(&[" "]).is_empty());
    assert_eq!(s.find_chats(&["loom"], 1).unwrap().len(), 1);
    // A word with SQL in it is only text.
    assert!(ids(&["%' OR 1=1 --"]).is_empty());

    assert_eq!(s.last_reply("a").unwrap(), None);
    s.append_message("a", &NewMessage { role: Role::Assistant, content: "Two at The Woolery.".into(), ..NewMessage::user("") }).unwrap();
    assert_eq!(s.last_reply("a").unwrap().as_deref(), Some("Two at The Woolery."));
}
