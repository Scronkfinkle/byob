//! Incognito chats: nothing about them on disk, nothing learned from them, gone when they end
//! (or when byob quits, or at the next start after a crash).

use std::path::{Path, PathBuf};

use byob_protocol::{ClientMsg, ServerMsg};
use serde_json::json;

use super::{StepCheck, World};

impl World {
    /// Start a new incognito chat; whether the state the engine sent with it says so.
    fn new_incognito(&mut self) -> bool {
        self.tell(ClientMsg::NewIncognitoChat);
        let mut incognito = false;
        self.wait(|m| match m {
            ServerMsg::State(s) => {
                incognito = s.incognito;
                None
            }
            ServerMsg::Artifacts { .. } => Some(()),
            _ => None,
        });
        incognito
    }

    /// The folder chat `id` works in, as the engine says.
    fn folder_of(&self, id: &str) -> PathBuf {
        self.engine.chat_workspace(id).unwrap_or_else(|| panic!("no chat {id}"))
    }
}

/// Every file under `dir` whose bytes contain `needle`.
fn files_with(dir: &Path, needle: &[u8]) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else { return out };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            out.extend(files_with(&p, needle));
        } else if std::fs::read(&p).is_ok_and(|b| b.windows(needle.len()).any(|w| w == needle)) {
            out.push(p);
        }
    }
    out
}

/// An incognito chat with an upload and a tool that writes a file: the turn works, its files
/// are in a temporary folder of its own, and nothing about it is in the store or anywhere in
/// byob's data folder (the database, settings, plugins' files). It's listed apart while it
/// lasts, never in search, and its turns lack the tools that keep things (memory, routines,
/// plugin authoring) that a normal chat has. Ending it (Delete) takes its folder and every
/// trace with it.
#[test]
fn an_incognito_chat_leaves_nothing_on_disk_and_its_folder_goes_when_it_ends() {
    let mut w = World::new();
    // A normal chat first: its turns have the tools incognito ones go without.
    w.model.says("Hello.");
    w.send("hi");
    let normal = w.model.last().system().to_owned();
    assert!(normal.contains("- routines: ") && normal.contains("- authoring: "), "{normal}");

    assert!(w.new_incognito(), "the state says the new chat is incognito");
    let upload = w.upload("diary.txt", b"zebra-secret-diary");
    w.model.calls("write_file", json!({"path": "notes.md", "content": "zebra-secret-notes"}));
    w.model.says("Noted the zebra-secret-answer.");
    let turn = w.send_with("Keep my zebra-secret-question", vec![upload.clone()]);
    turn.step("write_file").done();
    let chat = w.seen.chat.clone().expect("the chat was made");
    assert!(chat.incognito && chat.workspace.is_none(), "{chat:?}");
    let tools = w.model.last().tools();
    for off in crate::incognito::OFF {
        assert!(!tools.iter().any(|t| t == off), "{off} is offered in an incognito chat: {tools:?}");
    }
    // Nor are they listed to load: routines not at all, authoring with only plugin_status.
    let system = w.model.last().system().to_owned();
    assert!(!system.contains("- routines: ") && system.contains("(plugin_status)") && system.contains("- sheets: "), "{system}");

    let folder = w.folder_of(&chat.id);
    let base = crate::incognito::Root::new(Some(&byob_store::Paths::at(w.home.path()))).base;
    assert!(folder.starts_with(&base) && !folder.starts_with(w.home.path()), "{}", folder.display());
    assert!(folder.join(&upload).is_file() && folder.join("notes.md").is_file());

    // Nothing in the store, nor anywhere under the data folder.
    let store = w.store();
    assert!(store.chat(&chat.id).unwrap().is_none());
    assert!(store.find_chats(&["zebra"], 10).unwrap().is_empty());
    assert_eq!(files_with(w.home.path(), b"zebra-secret"), Vec::<PathBuf>::new());

    // Listed while it lasts (marked), from a fresh list too.
    w.tell(ClientMsg::ListChats { after: None, limit: 50 });
    w.wait(|m| matches!(m, ServerMsg::Chats { after: None, .. }).then_some(()));
    assert!(w.seen.listed().iter().any(|c| c.id == chat.id && c.incognito));

    // Ended: gone, folder and all.
    w.tell(ClientMsg::DeleteChat { id: chat.id.clone() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == chat.id).then_some(()));
    assert!(!folder.exists(), "its folder is gone");
    assert!(w.engine.chat_workspace(&chat.id).is_none());
    w.tell(ClientMsg::ListChats { after: None, limit: 50 });
    w.wait(|m| matches!(m, ServerMsg::Chats { after: None, .. }).then_some(()));
    assert!(!w.seen.listed().iter().any(|c| c.id == chat.id));
    assert_eq!(files_with(w.home.path(), b"zebra-secret"), Vec::<PathBuf>::new());
}

/// Quitting ends every incognito chat (its folder goes, and a new chat waiting to start
/// incognito loses its folder too); a crash that skipped that leaves folders the next start
/// sweeps away, but not those of a byob that still runs on the same data folder.
#[test]
fn quitting_ends_incognito_chats_and_a_start_sweeps_what_a_crash_left() {
    let mut w = World::new();
    w.new_incognito();
    w.model.says("Sure.");
    w.send("a private question");
    let first = w.folder_of(&w.chat_id());
    assert!(first.is_dir());
    w.engine.end_incognito();
    assert!(!first.exists(), "quitting removed it");

    // Another byob starts on the same data folder while this one runs (its engine stays up
    // here): this one's chat stays. What a crashed byob left (a folder no one holds) goes.
    w.new_incognito();
    w.model.says("Sure.");
    w.send("another private question");
    let second = w.folder_of(&w.chat_id());
    assert!(second.is_dir());
    let base = crate::incognito::Root::new(Some(&byob_store::Paths::at(w.home.path()))).base;
    let crashed = base.join("1-0-0").join("c0");
    std::fs::create_dir_all(&crashed).unwrap();
    std::fs::write(crashed.join("left.txt"), "x").unwrap();
    w.restart();
    assert!(second.is_dir(), "a running byob's incognito chat survives another's start");
    assert!(!crashed.exists(), "the start swept what a crash left");
    assert!(w.seen.listed().iter().all(|c| !c.incognito), "nothing incognito survives a restart");
}

/// Switching to another chat before the first message drops the incognito chat that was
/// about to start, folder included; an incognito chat can't take settings of its own (they'd
/// be saved) nor become a project.
#[test]
fn an_unstarted_incognito_chat_leaves_nothing_and_it_keeps_no_settings() {
    let mut w = World::new();
    w.new_incognito();
    let staged = w.upload("draft.txt", b"half a thought");
    let base = crate::incognito::Root::new(Some(&byob_store::Paths::at(w.home.path()))).base;
    let own: Vec<PathBuf> = std::fs::read_dir(&base).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    assert_eq!(own.len(), 1);
    let waiting: Vec<PathBuf> = std::fs::read_dir(&own[0]).unwrap().flatten().map(|e| e.path()).collect();
    assert_eq!(waiting.len(), 1);
    assert!(waiting[0].join(&staged).is_file());
    w.new_chat();
    assert!(!waiting[0].exists(), "the folder of the chat that never started is gone");

    w.new_incognito();
    w.model.says("Fine.");
    w.send("private");
    let chat = w.chat_id();
    w.tell(ClientMsg::SetConfig { scope: byob_protocol::ConfigScope::Chat, layer: byob_types::config::Layer::default(), api_key: None });
    let refused = w.wait(|m| match m {
        ServerMsg::Notice { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert!(refused.contains("incognito"), "{refused}");
    w.tell(ClientMsg::ChatToProject { chat: chat.clone() });
    let refused = w.wait(|m| match m {
        ServerMsg::Notice { text, .. } => Some(text.clone()),
        _ => None,
    });
    assert!(refused.contains("incognito"), "{refused}");
    assert!(!std::fs::read_to_string(w.home.path().join("workspaces.json")).unwrap_or_default().contains(&chat));
}

/// A plugin can't be switched for an incognito chat alone (that would be saved), neither
/// before its first message nor after; ending it leaves its id nowhere in the data folder.
#[test]
fn an_incognito_chat_takes_no_plugin_switch_of_its_own() {
    use byob_protocol::ConfigScope;
    let mut w = World::new();
    let refused = |w: &mut World| {
        w.tell(ClientMsg::SetPluginEnabled { scope: ConfigScope::Chat, plugin: "charts".into(), enabled: Some(false) });
        w.wait(|m| match m {
            ServerMsg::Notice { text, .. } => Some(text.clone()),
            _ => None,
        })
    };
    w.new_incognito();
    let text = refused(&mut w);
    assert!(text.contains("incognito"), "{text}");
    w.model.says("Sure.");
    w.send("private");
    let chat = w.chat_id();
    let text = refused(&mut w);
    assert!(text.contains("incognito"), "{text}");
    assert_eq!(files_with(w.home.path(), chat.as_bytes()), Vec::<PathBuf>::new());

    w.tell(ClientMsg::DeleteChat { id: chat.clone() });
    w.wait(|m| matches!(m, ServerMsg::ChatDeleted { id } if *id == chat).then_some(()));
    assert_eq!(files_with(w.home.path(), chat.as_bytes()), Vec::<PathBuf>::new());
}
