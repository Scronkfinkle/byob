//! Incognito chats, like a browser's private window.
//!
//! - **Nothing written for it.** Its messages, steps, grants, compactions, subagent runs and
//!   undo journal live in the store's memory only ([`byob_store::Incognito`]); its title
//!   is the first-line one (no titling request); it has no settings or key of its own.
//!   Its folder is a fresh temporary one ([`root`]), removed when the chat ends, and swept at
//!   startup if byob stopped without ending it ([`sweep`]).
//! - **Nothing learned or kept.** Its turns don't get the tools that keep things beyond the
//!   chat ([`OFF`]: memory, routines, plugin authoring), plugins' backends don't hear its
//!   events or answer its hooks, "always allow everywhere" counts for it alone, and phones
//!   never hear of it.
//! - **Out of every list.** Only the sidebar's Incognito section shows it while it lasts;
//!   search, the Library and the phone's `/chats` don't see it.
//!
//! It ends when a client deletes it ([`byob_protocol::ClientMsg::DeleteChat`], "End") or
//! byob quits ([`crate::EngineHandle::end_incognito`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use byob_store::Paths;

use crate::{ClientId, Engine, chats};

/// Tools an incognito chat's turns don't get: they keep things beyond the chat (memory,
/// routines, plugins and skills made or changed).
pub(crate) const OFF: [&str; 14] = [
    "remember",
    "forget",
    "create_routine",
    "update_routine",
    "delete_routine",
    "run_routine",
    "list_routines",
    "make_tool",
    "edit_plugin",
    "write_plugin_file",
    "keep_plugin",
    "remove_plugin",
    "save_skill",
    "text_me",
];

/// The bundled memory plugin (its tools keep what the model learned).
const MEMORY_PLUGIN: &str = "memory";

/// Folder (in the system's temporary folder) of this data folder's incognito chats.
pub(crate) fn root(paths: Option<&Paths>) -> PathBuf {
    let key = match paths {
        // Stable across runs (for the sweep) and versions: FNV-1a of the data folder.
        Some(p) => {
            let hash = p.data_dir.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
            format!("{hash:016x}")
        }
        // Nothing saved anyway: this process's own (tests run many engines at once).
        None => {
            static N: AtomicU64 = AtomicU64::new(0);
            format!("mem-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed))
        }
    };
    std::env::temp_dir().join("byob-incognito").join(key)
}

/// Remove every incognito folder under `root` (startup: what a crash left; quitting).
pub(crate) fn sweep(root: &Path) {
    match std::fs::remove_dir_all(root) {
        Ok(()) => log::info!("removed the folders of incognito chats at {}", root.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("removing the incognito folders at {}: {e}", root.display()),
    }
}

impl Engine {
    /// Whether `chat` is an incognito chat.
    pub(crate) fn is_incognito(&self, chat: &str) -> bool {
        self.store.is_incognito(chat)
    }

    /// Whether client `id` looks at an incognito chat or is about to start one.
    pub(crate) fn client_incognito(&self, id: ClientId) -> bool {
        match self.clients.get(&id) {
            Some(c) => match &c.chat {
                Some(chat) => self.is_incognito(chat),
                None => c.new_incognito.is_some(),
            },
            None => false,
        }
    }

    /// `ClientMsg::NewIncognitoChat`: the client's next chat is incognito. Its id and
    /// folder are made now; the chat itself with its first message.
    pub(crate) fn new_incognito_chat(&mut self, client: ClientId) {
        self.drop_new_incognito(client);
        let id = chats::new_chat_id();
        let folder = self.incognito_root.join(&id);
        if let Err(e) = std::fs::create_dir_all(&folder) {
            self.notice(client, format!("couldn't start an incognito chat: {e}"));
            return;
        }
        if let Some(c) = self.clients.get_mut(&client) {
            c.new_in = None;
            c.new_unattached = false;
            c.new_layer = byob_types::config::Layer::default();
            c.new_key = None;
            c.new_incognito = Some((id, folder));
        }
        self.show_chat(client, None);
    }

    /// The client won't start the incognito chat it was about to: its folder goes.
    pub(crate) fn drop_new_incognito(&mut self, client: ClientId) {
        if let Some((_, folder)) = self.clients.get_mut(&client).and_then(|c| c.new_incognito.take()) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    /// Everything about incognito chat `chat` outside the store: its folder (uploads, what
    /// its tools wrote, undo backups, its plan).
    pub(crate) fn erase_incognito_files(&self, folder: Option<&Path>) {
        if let Some(f) = folder.filter(|f| f.starts_with(&self.incognito_root))
            && let Err(e) = std::fs::remove_dir_all(f)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("removing an incognito chat's folder {}: {e}", f.display());
        }
    }

    /// Byob quits: every incognito chat ends (the store forgets them when it goes; their
    /// folders go now).
    pub(crate) fn end_incognito(&mut self) {
        let chats: Vec<String> = self.store.incognito_chats().map(|c| c.into_iter().map(|c| c.id).collect()).unwrap_or_default();
        for chat in &chats {
            self.stop_chat(chat);
        }
        let ids: Vec<ClientId> = self.clients.keys().copied().collect();
        for id in ids {
            self.drop_new_incognito(id);
        }
        sweep(&self.incognito_root);
    }

    /// Take what an incognito chat's turn mustn't have out of its plugins' offer: the tools
    /// that keep things ([`OFF`]) and hooks plugins' backends answer.
    pub(crate) fn incognito_composed(c: &mut crate::extensions::Composed) {
        for name in OFF {
            c.tools.remove(name);
        }
        let owned: Vec<String> = c.owners.iter().filter(|(_, o)| o.plugin == MEMORY_PLUGIN).map(|(n, _)| n.clone()).collect();
        for name in owned {
            c.tools.remove(&name);
        }
        c.hooks.retain(|b| matches!(b.run, crate::hooks::Runner::Native(_)));
    }
}
