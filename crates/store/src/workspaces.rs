//! Workspaces (a folder, a name and its own settings) and per-chat settings.
//!
//! Kept in byob's own folders, never in the workspace folder:
//! - `<config>/workspaces.json`: `{"workspaces": [{id, name, folder, created_at, config}]}`;
//! - `<data>/chat-settings.json`: `{"chats": {"<chat id>": {…layer…}}}`.
//!
//! A chat belongs to the workspace whose folder it was created in (`Chat::workspace`); a
//! folder seen on a chat without a workspace becomes one ([`Workspaces::ensure`]), so older
//! chats group without any migration. Ids are derived from the folder path, so registering
//! the same folder twice (or after a lost file) gives the same id. Files are read once and
//! written atomically after each change; a damaged one is kept aside (see `files`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use byob_types::config::Layer;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::error::{Result, StoreError};
use crate::files::{Loaded, load_json, save_json};
use crate::model::Millis;
use crate::paths::Paths;

/// Longest workspace name.
pub const MAX_NAME_CHARS: usize = 80;
/// Longest folder path a client may name.
pub const MAX_PATH_CHARS: usize = 4096;
/// Most folders a workspace links besides its own.
pub const MAX_LINKED_FOLDERS: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceRow {
    pub id: String,
    pub name: String,
    /// Canonical folder; chats created here belong to this workspace.
    pub folder: PathBuf,
    /// Other folders it works in (canonical, existing when linked): its chats may read and
    /// change them too. Its own `folder` is never one of them.
    #[serde(default, deserialize_with = "lenient_folders", skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<PathBuf>,
    #[serde(default, deserialize_with = "lenient")]
    pub created_at: Millis,
    /// Its own settings (see [`byob_types::config`]).
    #[serde(default, deserialize_with = "lenient")]
    pub config: Layer,
    /// What byob knows about the plugins in the folder's `.byob/plugins`, by id. A plugin
    /// with no record arrived with the folder (a clone or pull): its code waits for the
    /// user's OK.
    #[serde(default, deserialize_with = "lenient_trust", skip_serializing_if = "BTreeMap::is_empty")]
    pub plugin_trust: BTreeMap<String, PluginTrust>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// A field of the wrong shape (a hand edit) is its default, not an unreadable file.
fn lenient<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned + Default>(d: D) -> std::result::Result<T, D::Error> {
    let v = Value::deserialize(d)?;
    Ok(serde_json::from_value(v.clone()).unwrap_or_else(|e| {
        log::warn!("byob-store: ignoring a project's value {v}: {e}");
        T::default()
    }))
}

/// `plugin_trust`: an entry this build doesn't know (a newer byob's) is no record, so that
/// plugin asks again; the others stay.
fn lenient_trust<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<BTreeMap<String, PluginTrust>, D::Error> {
    let Value::Object(map) = Value::deserialize(d)? else { return Ok(BTreeMap::new()) };
    Ok(map
        .into_iter()
        .filter_map(|(id, v)| match serde_json::from_value(v.clone()) {
            Ok(t) => Some((id, t)),
            Err(_) => {
                log::warn!("byob-store: ignoring plugin {id}'s trust {v}");
                None
            }
        })
        .collect())
}

/// A list or map of entries read one by one: an entry that can't be read is dropped (and
/// logged), not the whole file.
fn each<T: serde::de::DeserializeOwned>(what: &str, v: Value) -> Option<T> {
    serde_json::from_value(v.clone()).map_err(|e| log::warn!("byob-store: ignoring {what} {v}: {e}")).ok()
}

fn lenient_rows<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<WorkspaceRow>, D::Error> {
    match Value::deserialize(d)? {
        Value::Array(items) => Ok(items.into_iter().filter_map(|v| each("a project", v)).collect()),
        _ => Ok(Vec::new()),
    }
}

fn lenient_chats<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<BTreeMap<String, Layer>, D::Error> {
    match Value::deserialize(d)? {
        Value::Object(map) => Ok(map.into_iter().filter_map(|(id, v)| each("a chat's settings", v).map(|l| (id, l))).collect()),
        _ => Ok(BTreeMap::new()),
    }
}

/// `folders` as hand edits may leave it: a value of the wrong shape is no folders, an entry
/// that isn't text is dropped, so one bad value doesn't make every project unreadable.
fn lenient_folders<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<PathBuf>, D::Error> {
    let v = Value::deserialize(d)?;
    let Value::Array(items) = v else {
        if !v.is_null() {
            log::warn!("byob-store: ignoring a project's folders {v}: not a list");
        }
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .filter_map(|f| match f {
            Value::String(s) => Some(PathBuf::from(s)),
            other => {
                log::warn!("byob-store: ignoring a project's folder {other}: not a path");
                None
            }
        })
        .collect())
}

/// Why a workspace plugin may (or may not) run its code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PluginTrust {
    /// byob wrote it (the model made it, or the user kept a chat's plugin here).
    Made,
    /// It came with the folder and the user turned it on.
    Trusted,
    /// It came with the folder and the user said no; not asked again.
    Declined,
}

impl PluginTrust {
    /// Its tools and servers may run.
    pub fn runs(self) -> bool {
        matches!(self, Self::Made | Self::Trusted)
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct WorkspacesFile {
    #[serde(default, deserialize_with = "lenient_rows")]
    workspaces: Vec<WorkspaceRow>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ChatsFile {
    #[serde(default, deserialize_with = "lenient_chats")]
    chats: BTreeMap<String, Layer>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Every workspace and every chat's own settings, in memory, saved on change.
#[derive(Debug, Default)]
pub struct Workspaces {
    file: Option<PathBuf>,
    chats_file: Option<PathBuf>,
    data: WorkspacesFile,
    chats: ChatsFile,
}

/// A stable id for a folder: `w` + 16 hex digits of its path's FNV-1a hash.
pub fn workspace_id(folder: &Path) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in folder.as_os_str().as_encoded_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("w{h:016x}")
}

/// What a folder is called when it becomes a workspace by itself: its last component.
pub fn default_name(folder: &Path) -> String {
    let name = folder.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    clean_name(&name).unwrap_or_else(|_| folder.display().to_string().chars().take(MAX_NAME_CHARS).collect())
}

/// A user-given name: trimmed, one line, not empty, at most [`MAX_NAME_CHARS`].
pub fn clean_name(name: &str) -> Result<String> {
    let name: String = name.trim().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    let name = name.trim().to_owned();
    if name.is_empty() {
        return Err(StoreError::Invalid("a workspace needs a name".into()));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(StoreError::Invalid(format!("workspace names are limited to {MAX_NAME_CHARS} characters")));
    }
    Ok(name)
}

/// A folder name for a new workspace called `name`: ASCII letters, digits and dashes.
pub fn folder_slug(name: &str) -> String {
    let mut slug = String::new();
    for c in name.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug: String = slug.trim_end_matches('-').chars().take(48).collect();
    if slug.is_empty() { "workspace".into() } else { slug }
}

fn now() -> Millis {
    chrono::Utc::now().timestamp_millis()
}

impl Workspaces {
    /// Read both files (missing → empty). Without `paths`, everything stays in memory.
    pub fn open(paths: Option<&Paths>) -> Loaded<Self> {
        let Some(paths) = paths else { return Loaded { value: Self::default(), warnings: Vec::new() } };
        let (file, chats_file) = (paths.workspaces(), paths.chat_settings());
        let data: Loaded<WorkspacesFile> = load_json(&file);
        let chats: Loaded<ChatsFile> = load_json(&chats_file);
        let mut warnings = data.warnings;
        warnings.extend(chats.warnings);
        let mut value = Self { file: Some(file), chats_file: Some(chats_file), data: data.value, chats: chats.value };
        // Hand edits may have duplicated a folder or an id: keep the first of each.
        let mut seen = std::collections::BTreeSet::new();
        value.data.workspaces.retain(|w| seen.insert(w.folder.clone()) && !w.id.is_empty());
        let mut ids = std::collections::BTreeSet::new();
        value.data.workspaces.retain(|w| ids.insert(w.id.clone()));
        for w in &warnings {
            log::warn!("byob-store: {w}");
        }
        Loaded { value, warnings }
    }

    fn save(&self) -> Result<()> {
        match &self.file {
            Some(f) => save_json(f, &self.data, None),
            None => Ok(()),
        }
    }

    fn save_chats(&self) -> Result<()> {
        match &self.chats_file {
            Some(f) => save_json(f, &self.chats, None),
            None => Ok(()),
        }
    }

    pub fn list(&self) -> &[WorkspaceRow] {
        &self.data.workspaces
    }

    pub fn get(&self, id: &str) -> Option<&WorkspaceRow> {
        self.data.workspaces.iter().find(|w| w.id == id)
    }

    /// The workspace of `folder`, matching the same folder by another path too (a symlink,
    /// macOS's /var vs /private/var, Windows' `\\?\` form). Exact matches win.
    pub fn by_folder(&self, folder: &Path) -> Option<&WorkspaceRow> {
        let list = &self.data.workspaces;
        list.iter().find(|w| w.folder == folder).or_else(|| {
            let real = folder.canonicalize().ok()?;
            list.iter().find(|w| w.folder.canonicalize().is_ok_and(|f| f == real))
        })
    }

    /// The workspace of `folder`, registering it (named after the folder, no settings of
    /// its own) if it has none yet. Returns it and whether it was new.
    pub fn ensure(&mut self, folder: &Path) -> Result<(WorkspaceRow, bool)> {
        if let Some(w) = self.by_folder(folder) {
            return Ok((w.clone(), false));
        }
        let row = WorkspaceRow {
            id: self.free_id(folder),
            name: default_name(folder),
            folder: folder.to_path_buf(),
            folders: Vec::new(),
            created_at: now(),
            config: Layer::default(),
            plugin_trust: BTreeMap::new(),
            extra: Map::new(),
        };
        self.data.workspaces.push(row.clone());
        self.save()?;
        Ok((row, true))
    }

    /// The folder's id, or a variant if a hand edit gave it to another folder.
    fn free_id(&self, folder: &Path) -> String {
        let base = workspace_id(folder);
        let mut id = base.clone();
        let mut n = 1u32;
        while self.get(&id).is_some() {
            n = n.saturating_add(1);
            id = format!("{base}-{n}");
        }
        id
    }

    /// Register `folder` as a new workspace called `name` with settings `config` (already
    /// validated). Refused if the folder already is one.
    pub fn create(&mut self, name: &str, folder: &Path, config: Layer) -> Result<WorkspaceRow> {
        let name = clean_name(name)?;
        if let Some(w) = self.by_folder(folder) {
            return Err(StoreError::Exists(format!("{} is already the workspace {:?};", folder.display(), w.name)));
        }
        let row = WorkspaceRow {
            id: self.free_id(folder),
            name,
            folder: folder.to_path_buf(),
            folders: Vec::new(),
            created_at: now(),
            config,
            plugin_trust: BTreeMap::new(),
            extra: Map::new(),
        };
        self.data.workspaces.push(row.clone());
        self.save()?;
        Ok(row)
    }

    fn find_mut(&mut self, id: &str) -> Result<&mut WorkspaceRow> {
        self.data.workspaces.iter_mut().find(|w| w.id == id).ok_or_else(|| StoreError::NotFound(format!("workspace {id}")))
    }

    pub fn rename(&mut self, id: &str, name: &str) -> Result<()> {
        let name = clean_name(name)?;
        self.find_mut(id)?.name = name;
        self.save()
    }

    /// Replace the other folders workspace `id` works in. Each must be absolute; its own
    /// folder and repeats are dropped; at most [`MAX_LINKED_FOLDERS`] are kept (more is an
    /// error, so nothing is silently lost). The caller checks they exist (and canonicalizes).
    pub fn set_folders(&mut self, id: &str, folders: &[PathBuf]) -> Result<()> {
        if folders.len() > MAX_LINKED_FOLDERS {
            return Err(StoreError::Invalid(format!("a project links at most {MAX_LINKED_FOLDERS} folders")));
        }
        if let Some(f) = folders.iter().find(|f| !f.is_absolute()) {
            return Err(StoreError::Invalid(format!("{} isn't a full path", f.display())));
        }
        let row = self.find_mut(id)?;
        let own = row.folder.clone();
        let mut kept: Vec<PathBuf> = Vec::new();
        for f in folders {
            if *f != own && !kept.contains(f) {
                kept.push(f.clone());
            }
        }
        row.folders = kept;
        self.save()
    }

    /// Replace a workspace's own settings (already validated).
    pub fn set_config(&mut self, id: &str, config: Layer) -> Result<()> {
        self.find_mut(id)?.config = config;
        self.save()
    }

    /// Set (or remove, `None`) field `key` of workspace `id`'s other fields (`extra`; a
    /// companion's computer has `companion`).
    pub fn set_extra(&mut self, id: &str, key: &str, value: Option<Value>) -> Result<()> {
        let row = self.find_mut(id)?;
        let changed = match value {
            Some(v) => row.extra.insert(key.to_owned(), v.clone()) != Some(v),
            None => row.extra.remove(key).is_some(),
        };
        if changed { self.save() } else { Ok(()) }
    }

    /// Record (or forget, `None`) what byob knows about plugin `plugin` of workspace `id`.
    pub fn set_plugin_trust(&mut self, id: &str, plugin: &str, trust: Option<PluginTrust>) -> Result<()> {
        let row = self.find_mut(id)?;
        let changed = match trust {
            Some(t) => row.plugin_trust.insert(plugin.to_owned(), t) != Some(t),
            None => row.plugin_trust.remove(plugin).is_some(),
        };
        if changed { self.save() } else { Ok(()) }
    }

    /// Forget a workspace (its folder is untouched). Its chats' settings are the caller's.
    pub fn remove(&mut self, id: &str) -> Result<WorkspaceRow> {
        let i = self.data.workspaces.iter().position(|w| w.id == id).ok_or_else(|| StoreError::NotFound(format!("workspace {id}")))?;
        let row = self.data.workspaces.remove(i);
        self.save()?;
        Ok(row)
    }

    /// Every chat that has settings of its own, by chat id.
    pub fn chat_configs(&self) -> &BTreeMap<String, Layer> {
        &self.chats.chats
    }

    /// A chat's own settings, if it has any.
    pub fn chat_config(&self, chat: &str) -> Option<&Layer> {
        self.chats.chats.get(chat)
    }

    /// Replace a chat's own settings (already validated); an empty layer removes them.
    pub fn set_chat_config(&mut self, chat: &str, config: Layer) -> Result<()> {
        if config.is_empty() {
            if self.chats.chats.remove(chat).is_none() {
                return Ok(());
            }
        } else {
            self.chats.chats.insert(chat.to_owned(), config);
        }
        self.save_chats()
    }

    /// A chat was deleted.
    pub fn forget_chat(&mut self, chat: &str) -> Result<()> {
        self.set_chat_config(chat, Layer::default())
    }
}

#[cfg(test)]
mod tests {
    use byob_types::config::{Approvals, EnvKind};

    use super::*;

    fn paths(dir: &Path) -> Paths {
        Paths::at(dir)
    }

    #[test]
    fn workspaces_persist_and_folders_register_once() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        let mut w = Workspaces::open(Some(&p)).value;
        assert!(w.list().is_empty());
        let (a, new) = w.ensure(Path::new("/home/me/proj")).unwrap();
        assert!(new && a.name == "proj" && a.id == workspace_id(Path::new("/home/me/proj")));
        let (again, new) = w.ensure(Path::new("/home/me/proj")).unwrap();
        assert!(!new && again.id == a.id);
        let cfg = Layer { env: Some(EnvKind::Container), image: Some("alpine".into()), ..Layer::default() };
        let b = w.create("  Data\nwork ", Path::new("/srv/data"), cfg.clone()).unwrap();
        assert_eq!(b.name, "Data work");
        assert!(matches!(w.create("dup", Path::new("/srv/data"), Layer::default()), Err(StoreError::Exists(_))));
        w.rename(&a.id, "Project").unwrap();
        assert!(w.rename(&a.id, "   ").is_err() && w.rename("nope", "x").is_err());
        w.set_config(&a.id, Layer { approvals: Some(Approvals::AllowEdits), ..Layer::default() }).unwrap();

        w.set_extra(&b.id, "companion", Some(Value::String("wren".into()))).unwrap();
        assert!(w.set_extra("nope", "companion", None).is_err());

        let back = Workspaces::open(Some(&p)).value;
        assert_eq!(back.by_folder(Path::new("/srv/data")).unwrap().extra.get("companion"), Some(&Value::String("wren".into())));
        assert_eq!(back.list().len(), 2);
        assert_eq!(back.get(&a.id).unwrap().name, "Project");
        assert_eq!(back.get(&a.id).unwrap().config.approvals, Some(Approvals::AllowEdits));
        assert_eq!(back.by_folder(Path::new("/srv/data")).unwrap().config, cfg);

        let mut back = back;
        let gone = back.remove(&b.id).unwrap();
        assert_eq!(gone.folder, Path::new("/srv/data"));
        assert!(back.remove(&b.id).is_err());
        assert_eq!(Workspaces::open(Some(&p)).value.list().len(), 1);
    }

    /// A project links other folders: kept across a restart, its own folder and repeats
    /// dropped, relative paths and too many refused (nothing silently lost).
    /// A full path on every platform (`/srv/app` isn't one on Windows).
    fn abs(p: &str) -> PathBuf {
        std::env::temp_dir().join(p)
    }

    #[test]
    fn a_project_keeps_the_other_folders_it_links() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        let mut w = Workspaces::open(Some(&p)).value;
        let a = w.create("App", &abs("srv/app"), Layer::default()).unwrap();
        assert!(a.folders.is_empty());
        let linked = [abs("srv/api"), abs("srv/app"), abs("srv/api"), abs("srv/docs")];
        w.set_folders(&a.id, &linked).unwrap();
        let back = Workspaces::open(Some(&p)).value;
        assert_eq!(back.get(&a.id).unwrap().folders, [abs("srv/api"), abs("srv/docs")]);
        assert!(w.set_folders(&a.id, &[PathBuf::from("relative")]).is_err());
        let many: Vec<PathBuf> = (0..=MAX_LINKED_FOLDERS).map(|i| PathBuf::from(format!("/srv/f{i}"))).collect();
        assert!(w.set_folders(&a.id, &many).is_err());
        assert_eq!(w.get(&a.id).unwrap().folders.len(), 2, "a refused change leaves what was there");
        assert!(w.set_folders("nope", &[]).is_err());
        // Older files (no `folders`) load, and an empty list isn't written.
        w.set_folders(&a.id, &[]).unwrap();
        let text = std::fs::read_to_string(p.workspaces()).unwrap();
        assert!(!text.contains("\"folders\""), "{text}");
    }

    /// Regression: a folder reached through a symlink (macOS's /var → /private/var, or
    /// Windows' `\\?\` canonical form) could be registered as a second workspace.
    #[cfg(unix)]
    #[test]
    fn the_same_folder_by_another_path_is_one_workspace() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        let real = d.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let mut w = Workspaces::open(Some(&p)).value;
        let (a, _) = w.ensure(&link).unwrap();
        assert_eq!(w.by_folder(&real.canonicalize().unwrap()).map(|r| r.id.clone()), Some(a.id.clone()));
        assert!(matches!(w.create("dup", &real.canonicalize().unwrap(), Layer::default()), Err(StoreError::Exists(_))));
        assert!(!w.ensure(&real).unwrap().1, "ensure found it too");
        // Folders that don't exist (any more) still match exactly.
        assert!(w.by_folder(Path::new("/nowhere/at/all")).is_none());
    }

    #[test]
    fn chat_settings_persist_and_empty_ones_are_dropped() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        let mut w = Workspaces::open(Some(&p)).value;
        w.set_chat_config("c1", Layer { model: Some("small".into()), ..Layer::default() }).unwrap();
        w.set_chat_config("c2", Layer { env: Some(EnvKind::Host), ..Layer::default() }).unwrap();
        let mut back = Workspaces::open(Some(&p)).value;
        assert_eq!(back.chat_config("c1").and_then(|l| l.model.as_deref()), Some("small"));
        back.set_chat_config("c1", Layer::default()).unwrap();
        back.forget_chat("c2").unwrap();
        back.forget_chat("never").unwrap();
        let back = Workspaces::open(Some(&p)).value;
        assert!(back.chat_config("c1").is_none() && back.chat_config("c2").is_none());
        assert!(!std::fs::read_to_string(p.chat_settings()).unwrap().contains("c1"));
    }

    #[test]
    fn damaged_or_hand_edited_files_are_survivable() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        std::fs::write(p.workspaces(), "{not json").unwrap();
        let loaded = Workspaces::open(Some(&p));
        assert!(loaded.value.list().is_empty() && !loaded.warnings.is_empty());
        assert!(d.path().join("workspaces.json.corrupt").exists(), "the damaged file is kept");
        // Duplicate folders and ids, a bad config value and unknown keys.
        std::fs::write(
            p.workspaces(),
            r#"{"workspaces":[
                {"id":"w1","name":"A","folder":"/a","config":{"approvals":"maybe","model":"m"},"color":"red"},
                {"id":"w2","name":"A again","folder":"/a"},
                {"id":"w1","name":"B","folder":"/b"}
            ],"version":3}"#,
        )
        .unwrap();
        let mut w = Workspaces::open(Some(&p)).value;
        assert_eq!(w.list().len(), 1);
        assert_eq!(w.get("w1").unwrap().config, Layer { model: Some("m".into()), ..Layer::default() });
        w.rename("w1", "Renamed").unwrap();
        let text = std::fs::read_to_string(p.workspaces()).unwrap();
        assert!(text.contains("\"color\": \"red\"") && text.contains("\"version\": 3"), "unknown fields are kept: {text}");
    }

    /// A file 0.3.10 wrote (no `folders`) loads with everything in it, and gets `folders`
    /// added without losing the rest.
    #[test]
    fn a_file_from_before_linked_folders_loads_and_keeps_everything() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        std::fs::write(
            p.workspaces(),
            r#"{"workspaces":[{"id":"w1","name":"App","folder":"/srv/app","created_at":7,
                "config":{"model":"m","instructions":"Be brief."},"plugin_trust":{"calc":"trusted"}}]}"#,
        )
        .unwrap();
        let mut w = Workspaces::open(Some(&p)).value;
        let row = w.get("w1").unwrap().clone();
        assert!(row.folders.is_empty());
        assert_eq!((row.name.as_str(), row.created_at, row.config.model.as_deref()), ("App", 7, Some("m")));
        assert_eq!(row.plugin_trust.get("calc"), Some(&PluginTrust::Trusted));
        w.set_folders("w1", &[abs("srv/api")]).unwrap();
        let back = Workspaces::open(Some(&p)).value;
        let row = back.get("w1").unwrap();
        assert_eq!(row.folders, [abs("srv/api")]);
        assert_eq!(row.config.instructions.as_deref(), Some("Be brief."));
        assert_eq!(row.plugin_trust.get("calc"), Some(&PluginTrust::Trusted));
    }

    /// Regression: a hand-edited `folders` of the wrong shape (`null`, one string, a number
    /// in the list) made the whole file unreadable, so every project was set aside.
    #[test]
    fn a_bad_folders_value_loses_only_itself() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        std::fs::write(
            p.workspaces(),
            r#"{"workspaces":[
                {"id":"w1","name":"A","folder":"/a","folders":null},
                {"id":"w2","name":"B","folder":"/b","folders":"/srv/api"},
                {"id":"w3","name":"C","folder":"/c","folders":["/srv/api", 5, "/srv/docs"]}
            ]}"#,
        )
        .unwrap();
        let loaded = Workspaces::open(Some(&p));
        assert!(loaded.warnings.is_empty(), "{:?}", loaded.warnings);
        let w = loaded.value;
        assert_eq!(w.list().len(), 3);
        assert!(w.get("w1").unwrap().folders.is_empty() && w.get("w2").unwrap().folders.is_empty());
        assert_eq!(w.get("w3").unwrap().folders, [PathBuf::from("/srv/api"), PathBuf::from("/srv/docs")]);
    }

    /// Regression: one project's plugin trust a newer byob wrote (a value this build doesn't
    /// know), a `config` or `created_at` of the wrong shape, or a row missing its folder made
    /// the whole file unreadable, so every project was set aside. Now each loses only itself,
    /// and a chat's settings that aren't an object lose only that chat's.
    #[test]
    fn one_bad_project_or_chat_loses_only_itself() {
        let d = tempfile::tempdir().unwrap();
        let p = paths(d.path());
        std::fs::write(
            p.workspaces(),
            r#"{"workspaces":[
                {"id":"w1","name":"A","folder":"/a","plugin_trust":{"calc":"trusted","new":"pending"}},
                {"id":"w2","name":"B","folder":"/b","config":"oops","created_at":"yesterday"},
                {"id":"w3","name":"C"},
                {"id":"w4","name":"D","folder":"/d","config":{"model":"m"}}
            ]}"#,
        )
        .unwrap();
        std::fs::write(p.chat_settings(), r#"{"chats":{"c1":{"model":"small"},"c2":"oops"}}"#).unwrap();
        let w = Workspaces::open(Some(&p)).value;
        let ids: Vec<&str> = w.list().iter().map(|r| r.id.as_str()).collect();
        assert_eq!(ids, ["w1", "w2", "w4"]);
        let w1 = w.get("w1").unwrap();
        assert_eq!(w1.plugin_trust.get("calc"), Some(&PluginTrust::Trusted));
        assert!(!w1.plugin_trust.contains_key("new"), "an unknown trust is no record: the plugin asks again");
        assert_eq!(w.get("w2").unwrap().config, Layer::default());
        assert_eq!(w.get("w4").unwrap().config.model.as_deref(), Some("m"));
        assert_eq!(w.chat_config("c1").and_then(|l| l.model.as_deref()), Some("small"));
        assert!(w.chat_config("c2").is_none());
        assert!(!d.path().join("workspaces.json.corrupt").exists());
    }

    #[test]
    fn names_and_slugs() {
        assert_eq!(folder_slug("My Data Project!"), "my-data-project");
        assert_eq!(folder_slug("  ünïcode  "), "n-code");
        assert_eq!(folder_slug("***"), "workspace");
        assert_eq!(default_name(Path::new("/")), "/");
        assert!(clean_name(&"x".repeat(MAX_NAME_CHARS + 1)).is_err());
        let mem = Workspaces::open(None).value;
        assert!(mem.list().is_empty());
    }
}
