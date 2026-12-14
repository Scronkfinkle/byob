//! Incognito chats, like a browser's private window.
//!
//! - **Nothing written for it.** Its messages, steps, grants, compactions, subagent runs and
//!   undo journal live in the store's memory only ([`byob_store::Incognito`]); its title
//!   is the first-line one (no titling request); it has no settings or key of its own.
//!   Its folder is a fresh private temporary one ([`Root`]), removed when the chat ends, and
//!   swept at the next start if byob stopped without ending it ([`Root::sweep`]).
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

/// Where this byob keeps its incognito chats' folders while they last.
///
/// `<base>/<instance>/<chat>`: `base` is private to the user (`byob-incognito-<key>`, made
/// `0700` on Unix, in `$XDG_RUNTIME_DIR` when there is one, else the system's temporary
/// folder), one per data folder; `instance` is this process's own, held by a lock on
/// `<base>/<instance>.lock` for as long as it runs. Another byob on the same data folder (a
/// scripted run beside the real one) has its own instance, which neither the sweep at startup
/// nor quitting touches while it runs.
#[derive(Debug)]
pub(crate) struct Root {
    pub(crate) base: PathBuf,
    instance: String,
    /// The lock that says the instance is alive (taken with the first incognito chat).
    lock: Option<std::fs::File>,
}

impl Root {
    pub(crate) fn new(paths: Option<&Paths>) -> Self {
        static N: AtomicU64 = AtomicU64::new(0);
        let started = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
        let instance = format!("{}-{started}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        Self { base: base(paths), instance, lock: None }
    }

    /// This process's folder of incognito chats.
    pub(crate) fn own(&self) -> PathBuf {
        self.base.join(&self.instance)
    }

    /// Make the folders (private, ours) and take the lock; then `own()` is ready for a chat.
    pub(crate) fn ready(&mut self) -> std::io::Result<PathBuf> {
        private_dir(&self.base)?;
        if self.lock.is_none() {
            let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(self.lock_path())?;
            check_owner(&self.base, &self.lock_path())?;
            lock.try_lock().map_err(|e| std::io::Error::other(format!("the incognito folder is in use: {e}")))?;
            self.lock = Some(lock);
        }
        let own = self.own();
        private_dir(&own)?;
        Ok(own)
    }

    fn lock_path(&self) -> PathBuf {
        self.base.join(format!("{}.lock", self.instance))
    }

    /// Byob quits: this process's folders go (another byob's stay).
    pub(crate) fn end(&mut self) {
        remove(&self.own());
        if self.lock.take().is_some() {
            let _ = std::fs::remove_file(self.lock_path());
        }
    }

    /// Startup: the folders of byobs that stopped without ending their incognito chats (a
    /// crash) go; those of a byob that still runs (it holds its lock) stay.
    pub(crate) fn sweep(&self) {
        let Ok(meta) = std::fs::symlink_metadata(&self.base) else { return };
        if !meta.is_dir() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(&self.base) else { return };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name == self.instance {
                continue;
            }
            if let Some(inst) = name.strip_suffix(".lock") {
                // A lock whose folder is gone, not held: left by a byob that stopped. A new one
                // may be a byob's between making it and locking it (its folder comes after):
                // removed then, that byob would hold a lock no later start could see.
                let settled = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= LOCK_SETTLED));
                if inst != self.instance && settled && !self.base.join(inst).exists() && std::fs::File::open(e.path()).is_ok_and(|f| f.try_lock().is_ok()) {
                    let _ = std::fs::remove_file(e.path());
                }
                continue;
            }
            if e.file_type().is_ok_and(|t| !t.is_dir()) {
                continue;
            }
            let lock_path = self.base.join(format!("{name}.lock"));
            let alive = match std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&lock_path) {
                Ok(f) => match f.try_lock() {
                    Ok(()) => false,
                    Err(std::fs::TryLockError::WouldBlock) => true,
                    Err(std::fs::TryLockError::Error(err)) => {
                        log::warn!("checking {}: {err}", lock_path.display());
                        true
                    }
                },
                Err(err) => {
                    log::warn!("checking {}: {err}", lock_path.display());
                    true
                }
            };
            if !alive {
                // The lock is let go (closed) before the folder goes (Windows wants that).
                remove(&e.path());
                let _ = std::fs::remove_file(&lock_path);
                log::info!("removed the folders of incognito chats a stopped byob left at {}", e.path().display());
            }
        }
    }
}

/// How old a lock file without its folder must be before the sweep takes it as left over.
const LOCK_SETTLED: std::time::Duration = std::time::Duration::from_secs(60);

/// The base folder for this data folder's incognito chats.
fn base(paths: Option<&Paths>) -> PathBuf {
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
    parent().join(format!("byob-incognito-{key}"))
}

/// The user's runtime folder (private, in memory on most Linux systems), else the system's
/// temporary folder.
fn parent() -> PathBuf {
    #[cfg(unix)]
    if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_absolute() && d.is_dir()) {
        return dir;
    }
    std::env::temp_dir()
}

/// Make folder `dir` only its owner can enter, or check that the one there is a real folder
/// of ours that only we can enter (fixing its mode if it's ours).
fn private_dir(dir: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    match b.create(dir) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    let meta = std::fs::symlink_metadata(dir)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other(format!("{} is not a folder", dir.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| std::io::Error::other(format!("{} is open to others and can't be closed: {e}", dir.display())))?;
        }
    }
    Ok(())
}

/// The base folder belongs to whoever made `ours` (a file just opened in it): someone else's
/// folder, made first to catch our files, is refused.
fn check_owner(dir: &Path, ours: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (d, f) = (std::fs::symlink_metadata(dir)?, std::fs::symlink_metadata(ours)?);
        if d.uid() != f.uid() {
            let _ = std::fs::remove_file(ours);
            return Err(std::io::Error::other(format!("{} belongs to another user", dir.display())));
        }
    }
    #[cfg(not(unix))]
    let _ = (dir, ours);
    Ok(())
}

fn remove(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("removing the incognito folders at {}: {e}", dir.display()),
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
        let folder = match self.incognito_root.ready() {
            Ok(own) => own.join(&id),
            Err(e) => {
                self.notice(client, format!("couldn't start an incognito chat: {e}"));
                return;
            }
        };
        if let Err(e) = private_dir(&folder) {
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
        if let Some(f) = folder.filter(|f| f.starts_with(self.incognito_root.own()))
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
        self.incognito_root.end();
    }

    /// Take what an incognito chat's turn mustn't have out of its plugins' offer: the tools
    /// that keep things ([`OFF`]) and hooks plugins' backends answer.
    pub(crate) fn incognito_composed(c: &mut crate::extensions::Composed) {
        for name in OFF {
            c.tools.remove(name);
        }
        let owned: Vec<String> = c.owners.iter().filter(|(_, o)| o.plugin == MEMORY_PLUGIN).map(|(n, _)| n.clone()).collect();
        for name in &owned {
            c.tools.remove(name);
        }
        // On-demand plugins list only what is left (routines go altogether).
        let on_demand = c.on_demand.without(|t| OFF.contains(&t) || owned.iter().any(|o| o == t));
        if on_demand != c.on_demand {
            let (old, new) = (c.on_demand.index(), on_demand.index());
            c.prompt = c.prompt.replace(&old, &new).trim().to_owned();
            c.on_demand = on_demand;
        }
        c.hooks.retain(|b| matches!(b.run, crate::hooks::Runner::Native(_)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sweep at startup leaves alone the folders of a byob that still runs on the same
    /// data folder (a scripted run beside the real one) and takes those of one that stopped
    /// without ending its chats.
    #[test]
    fn the_sweep_spares_a_running_byob_and_takes_what_a_stopped_one_left() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::at(home.path());
        let mut running = Root::new(Some(&paths));
        let live = running.ready().unwrap().join("c1");
        std::fs::create_dir(&live).unwrap();
        std::fs::write(live.join("diary.txt"), "x").unwrap();
        let mut crashed = Root::new(Some(&paths));
        let left = crashed.ready().unwrap().join("c2");
        std::fs::create_dir(&left).unwrap();
        drop(crashed); // a crash: no end(), the lock goes with the process

        let starting = Root::new(Some(&paths));
        starting.sweep();
        assert!(live.join("diary.txt").is_file(), "a running byob's chat survives another's start");
        assert!(!left.exists(), "a stopped byob's chat is swept");

        // Quitting takes only its own.
        let mut other = Root::new(Some(&paths));
        let theirs = other.ready().unwrap().join("c3");
        std::fs::create_dir(&theirs).unwrap();
        running.end();
        assert!(!live.exists() && theirs.is_dir());
        other.end();
        let left: Vec<_> = std::fs::read_dir(&starting.base).unwrap().flatten().map(|e| e.file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
    }

    /// Another byob's start that sweeps while this one has made its lock file but not yet
    /// locked it leaves the file (else this byob's folder would later be swept as left over,
    /// while it runs); a lock file left long ago without its folder goes.
    #[test]
    fn the_sweep_leaves_a_lock_file_being_taken() {
        let home = tempfile::tempdir().unwrap();
        let paths = Paths::at(home.path());
        let mut taking = Root::new(Some(&paths));
        private_dir(&taking.base).unwrap();
        // `ready()` up to its lock: the file is there, not locked yet, no folder.
        std::fs::File::create(taking.lock_path()).unwrap();
        Root::new(Some(&paths)).sweep();
        assert!(taking.lock_path().is_file(), "the lock file being taken stays");
        let live = taking.ready().unwrap().join("c1");
        std::fs::create_dir(&live).unwrap();
        Root::new(Some(&paths)).sweep();
        assert!(live.is_dir(), "its chat survives a later start");

        let stale = taking.base.join("9-9-9.lock");
        let f = std::fs::File::create(&stale).unwrap();
        f.set_modified(std::time::SystemTime::now() - LOCK_SETTLED - std::time::Duration::from_secs(5)).unwrap();
        drop(f);
        Root::new(Some(&paths)).sweep();
        assert!(!stale.exists(), "a lock file left long ago goes");
        taking.end();
    }

    /// The folders are the user's alone: made 0700, and one found open to others is closed.
    #[cfg(unix)]
    #[test]
    fn incognito_folders_are_private() {
        use std::os::unix::fs::PermissionsExt;
        let home = tempfile::tempdir().unwrap();
        let mut root = Root::new(Some(&Paths::at(home.path())));
        let own = root.ready().unwrap();
        for dir in [&root.base, &own] {
            assert_eq!(std::fs::metadata(dir).unwrap().permissions().mode() & 0o777, 0o700, "{}", dir.display());
        }
        root.end();
        std::fs::set_permissions(&root.base, std::fs::Permissions::from_mode(0o777)).unwrap();
        let mut again = Root::new(Some(&Paths::at(home.path())));
        again.ready().unwrap();
        assert_eq!(std::fs::metadata(&again.base).unwrap().permissions().mode() & 0o777, 0o700);
        again.end();
        let _ = std::fs::remove_dir(&again.base);
    }

    /// Each user's base folder is their own (named by their data folder), so one user's
    /// incognito folder never blocks another's.
    #[test]
    fn each_data_folder_has_its_own_base() {
        let (a, b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (ra, rb) = (Root::new(Some(&Paths::at(a.path()))), Root::new(Some(&Paths::at(b.path()))));
        assert_ne!(ra.base, rb.base);
        assert!(ra.base.file_name().unwrap().to_string_lossy().starts_with("byob-incognito-"));
    }
}
