//! Chats over restarts: pinned, archived, brought back, and which one a client opens.

use byob_protocol::{ChatSummary, ClientMsg, ServerMsg};
use serde_json::json;

use super::{StepCheck, World};
use crate::test_store::folder_too;

/// Make a chat with one exchange; returns its id.
fn chat(w: &mut World, text: &str) -> String {
    w.new_chat();
    w.model.says("Noted.");
    assert_eq!(w.send(text).error, None);
    w.chat_id()
}

fn summary<'a>(w: &'a World, id: &str) -> &'a ChatSummary {
    w.seen.listed().into_iter().find(|c| c.id == id).unwrap_or_else(|| panic!("{id} isn't listed"))
}

fn pin(w: &mut World, id: &str, pinned: bool) {
    w.tell(ClientMsg::PinChat { id: id.into(), pinned });
    w.wait(|m| matches!(m, ServerMsg::ChatUpdated(s) if s.id == id && s.pinned_at.is_some() == pinned).then_some(()));
}

fn archive(w: &mut World, id: &str, archived: bool) {
    w.tell(ClientMsg::ArchiveChat { id: id.into(), archived });
    w.wait(|m| matches!(m, ServerMsg::ChatUpdated(s) if s.id == id && s.archived_at.is_some() == archived).then_some(()));
}

fn opened(w: &World) -> Option<String> {
    w.seen.chat.as_ref().map(|c| c.id.clone())
}

/// Regression (2a8be5d): archiving the latest chat, restarting and reconnecting opened the
/// archived chat again (archiving doesn't touch its last-active time). A client opens the
/// most recent chat that isn't archived, after restarts and reconnects alike; pinning
/// brings an archived chat back, archiving unpins; with every chat archived a client starts
/// a new one, and its first message makes a new chat rather than reviving one.
#[test]
fn archived_chats_stay_out_of_the_way_across_restarts() {
    let mut w = World::new();
    let garden = chat(&mut w, "Plan the garden");
    let seeds = chat(&mut w, "Order the seeds");
    pin(&mut w, &garden, true);
    archive(&mut w, &seeds, true);

    w.restart();
    assert_eq!(opened(&w), Some(garden.clone()), "the archived latest chat isn't reopened");
    assert!(summary(&w, &garden).pinned_at.is_some(), "the pin survived the restart");
    assert!(summary(&w, &seeds).archived_at.is_some(), "the archive survived the restart");
    w.reconnect();
    assert_eq!(opened(&w), Some(garden.clone()), "nor on reconnecting");

    // Pinning the archived chat brings it back; it's the latest again.
    pin(&mut w, &seeds, true);
    assert!(summary(&w, &seeds).archived_at.is_none());
    w.restart();
    assert_eq!(opened(&w), Some(seeds.clone()));
    let s = summary(&w, &seeds);
    assert!(s.pinned_at.is_some() && s.archived_at.is_none(), "{s:?}");

    // Archiving a pinned chat unpins it.
    archive(&mut w, &garden, true);
    w.restart();
    let g = summary(&w, &garden);
    assert!(g.archived_at.is_some() && g.pinned_at.is_none(), "{g:?}");
    assert_eq!(opened(&w), Some(seeds.clone()));

    // Everything archived: a client starts on a new chat, and talking makes a third one.
    archive(&mut w, &seeds, true);
    w.restart();
    assert_eq!(opened(&w), None, "nothing to reopen: a new chat");
    w.model.says("Fresh start.");
    w.send("Something new");
    let third = w.chat_id();
    assert!(third != garden && third != seeds);
    assert!(summary(&w, &seeds).archived_at.is_some() && summary(&w, &garden).archived_at.is_some(), "neither came back");
    w.restart();
    assert_eq!(opened(&w), Some(third));
    // What's on disk agrees with what was shown.
    let store = w.store();
    assert!(store.chat(&garden).unwrap().is_some_and(|c| c.archived_at.is_some() && c.pinned_at.is_none()));
}

folder_too!(
    archived_chats_stay_out_of_the_way_across_restarts,
    deleting_a_project_chat_takes_its_own_uploads_and_plan,
    removing_a_project_leaves_every_file_in_its_folder,
    deleting_a_chat_takes_its_undo_backups
);

/// Wait for every client to hear that `id` was deleted.
fn delete(w: &mut World, id: &str) {
    w.tell(ClientMsg::DeleteChat { id: id.into() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id: gone } if gone == id).then_some(()));
}

/// Deleting a chat deletes what only it had: in a project, the files it attached that no
/// other chat there attached (a file another chat attached too stays), and its plan; what it
/// made (an artifact) stays, in the Library as from a deleted chat. Before, every upload and
/// plan file stayed in the project for good.
#[test]
fn deleting_a_project_chat_takes_its_own_uploads_and_plan() {
    let mut w = World::new();
    w.new_chat();
    let own = w.upload("receipt.txt", b"coffee 3.20");
    let shared = w.upload("budget.csv", b"month,spent\nmay,40\n");
    w.model.calls("create_artifact", json!({"title": "Spending", "filename": "spending.md", "content": "# Spending\n"}));
    w.model.says("Noted.");
    w.send_with("Keep these", vec![own.clone(), shared.clone()]).step("create_artifact").done();
    let first = w.chat_id();
    w.file(&format!(".byob/plans/{first}.json"), r#"{"steps":[{"text":"Add it up","status":"pending"}]}"#);
    w.file(".byob/plans/someone-else.json", r#"{"steps":[]}"#);

    w.new_chat();
    w.model.says("Same budget.");
    w.send_with("Look at the budget again", vec![shared.clone()]);
    let second = w.chat_id();
    assert!(w.read(&own).is_some() && w.read(&shared).is_some());

    delete(&mut w, &first);
    assert_eq!(w.read(&own), None, "the upload only it attached is gone");
    assert!(w.read(&shared).is_some(), "the one another chat attached stays");
    assert_eq!(w.read(&format!(".byob/plans/{first}.json")), None, "its plan is gone");
    assert!(w.read(".byob/plans/someone-else.json").is_some());
    assert_eq!(byob_tools::artifact::list(&w.project, &first).len(), 1, "what it made stays");

    delete(&mut w, &second);
    assert_eq!(w.read(&shared), None, "once no chat attached it, it goes too");
}

/// A chat without a project has its own folder: deleting it takes its uploads, the first
/// message's ones included. Regression: those were saved in the shared folder new chats
/// without a project wait in, so the chat couldn't show them and they stayed for good.
#[test]
fn deleting_a_chat_without_a_project_takes_its_uploads() {
    let mut w = World::new();
    w.tell(ClientMsg::NewUnattachedChat);
    w.wait(|m| matches!(m, ServerMsg::Artifacts { .. }).then_some(()));
    let photo = w.upload("photo.txt", b"a cat");
    w.model.says("A cat.");
    w.send_with("What is it?", vec![photo.clone()]);
    let chat = w.chat_id();
    let folder = w.home.path().join("chats-files").join(&chat);
    assert!(folder.join(&photo).is_file(), "the first message's upload is in the chat's own folder");
    assert!(!w.home.path().join("chats-files/drafts").join(&photo).exists());
    w.model.says("Still a cat.");
    let later = w.upload("again.txt", b"another cat");
    w.send_with("And this?", vec![later.clone()]);
    assert!(folder.join(&later).is_file());

    delete(&mut w, &chat);
    assert!(!folder.join("uploads").exists(), "its uploads are gone");
}

/// Removing a project deletes its chats but no file of the project's folder ("the folder and
/// its files stay"). Regression: the project's chats were deleted one by one like any chat,
/// so the last one took every upload (and the plans) with it.
#[test]
fn removing_a_project_leaves_every_file_in_its_folder() {
    let mut w = World::new();
    w.new_chat();
    let a = w.upload("a.pdf", b"first");
    w.model.says("Got it.");
    w.send_with("Keep a", vec![a.clone()]);
    let first = w.chat_id();
    w.file(&format!(".byob/plans/{first}.json"), r#"{"steps":[]}"#);
    w.new_chat();
    let b = w.upload("b.csv", b"second");
    w.model.says("Got it.");
    w.send_with("Keep b", vec![b.clone()]);
    let here = w.project.display().to_string();
    let id = w.seen.workspaces.iter().find(|ws| ws.folder == here).map(|ws| ws.id.clone());
    let id = id.unwrap_or_else(|| panic!("no project for {here}: {:?}", w.seen.workspaces));

    w.tell(ClientMsg::RemoveWorkspace { id: id.clone(), clean: false });
    w.wait(|m| matches!(m, ServerMsg::Workspaces { items, .. } if !items.iter().any(|ws| ws.id == id)).then_some(()));
    assert!(w.read(&a).is_some() && w.read(&b).is_some(), "its uploads stay");
    assert!(w.read(&format!(".byob/plans/{first}.json")).is_some(), "its plans stay");
}

/// Deleting a chat takes the backups its replies kept to undo file changes (in a project,
/// only its own: another chat's stay). Regression: they stayed in `.byob/undo` for good.
#[test]
fn deleting_a_chat_takes_its_undo_backups() {
    let mut w = World::new();
    w.file("notes.md", "old notes");
    w.new_chat();
    w.model.calls("write_file", json!({"path": "notes.md", "content": "new notes"}));
    w.model.says("Rewrote it.");
    w.send("Rewrite my notes").step("write_file").done();
    let first = w.chat_id();
    w.new_chat();
    w.model.calls("write_file", json!({"path": "notes.md", "content": "newer notes"}));
    w.model.says("Again.");
    w.send("Once more").step("write_file").done();
    let undo = w.project.join(byob_tools::undo::UNDO_DIR);
    let backups =
        || -> Vec<String> { std::fs::read_dir(&undo).map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default() };
    assert_eq!(backups().len(), 2, "{:?}", backups());

    delete(&mut w, &first);
    assert_eq!(backups().len(), 1, "only the other chat's backup stays: {:?}", backups());
    assert_eq!(w.read("notes.md").as_deref(), Some("newer notes"));
}
