//! Files in the conversation, engine side:
//!
//! - **Uploads**: chunks from [`ClientMsg::Upload`](byob_protocol::ClientMsg::Upload) are
//!   staged in `.byob/incoming/` and moved to `uploads/<safe, unique name>` in the workspace
//!   when complete. Only paths that came out of an upload may be attached to a message.
//! - **Telling the model**: an attached file is named in the user message with its path and
//!   size; a CSV gets its header and first rows; a PNG/JPEG goes along as an `image_url`
//!   part (downscaled) for vision models. A message keeps its attachments (the store holds
//!   the paths), so when a chat's history is rebuilt for a later turn, or after a restart,
//!   earlier messages are made again the same way from the saved files ([`resend`]).
//! - **Media**: charts and images a tool created become [`MediaRef`]s on its step; clients
//!   fetch them with `GetMedia`, answered only for paths the transcript references.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use byob_llm::ChatMessage;
use byob_protocol::artifact::Picture;
use byob_protocol::media::{self, MAX_ATTACHMENTS, MAX_IMAGE_BYTES, MAX_UPLOAD_BYTES, UPLOAD_CHUNK_BYTES};
use byob_protocol::{Entry, MediaContent, MediaKind, MediaRef, ServerMsg};
use byob_tools::images::fit as fit_image;
use byob_tools::sandbox;

/// Workspace folder uploads are saved in.
pub const UPLOAD_DIR: &str = "uploads";
/// Staging folder for unfinished uploads (inside byob's reserved `.byob`).
const INCOMING_DIR: &str = ".byob/incoming";
/// Unfinished uploads one client may have at a time, and all clients together.
const MAX_OPEN_PER_CLIENT: usize = 8;
const MAX_OPEN_TOTAL: usize = 32;
/// Longest file name kept (characters, extension included).
const MAX_NAME_CHARS: usize = 100;
/// Chart files larger than this are not served.
const MAX_CHART_FILE: u64 = 8 * 1024 * 1024;
/// Images larger than this on disk are not decoded.
const MAX_IMAGE_FILE: u64 = byob_tools::images::MAX_IMAGE_FILE;
/// Longest side of an image sent to clients, and to the model.
const CLIENT_IMAGE_SIDE: u32 = byob_tools::artifact_types::image::CLIENT_IMAGE_SIDE;
const MODEL_IMAGE_SIDE: u32 = byob_tools::images::MODEL_IMAGE_SIDE;
/// CSV preview given to the model.
const PREVIEW_LINES: usize = 8;
const PREVIEW_CHARS: usize = 2_000;

type ClientId = u64;

struct Partial {
    file: File,
    staged: PathBuf,
    name: String,
    size: u64,
    written: u64,
}

/// Unfinished uploads and the paths finished ones were saved to.
#[derive(Default)]
pub struct Uploads {
    open: BTreeMap<(ClientId, u64), Partial>,
    /// Uploads that failed; their remaining chunks are dropped silently.
    failed: BTreeSet<(ClientId, u64)>,
    /// Workspace-relative paths of finished uploads (may be attached to messages).
    saved: BTreeMap<String, u64>,
}

/// One upload chunk, as received.
pub struct Chunk<'a> {
    pub upload: u64,
    pub name: &'a str,
    pub size: u64,
    pub offset: u64,
    pub data: &'a str,
    pub done: bool,
}

impl Uploads {
    /// Take one chunk. Returns the reply for the uploader, if this chunk ends the upload.
    pub fn chunk(&mut self, workspace: &Path, client: ClientId, c: &Chunk<'_>) -> Option<ServerMsg> {
        let key = (client, c.upload);
        if self.failed.contains(&key) {
            return None;
        }
        let result = self.take(workspace, key, c);
        let reply = |attachment: Option<MediaRef>, error: Option<String>| ServerMsg::Uploaded { upload: c.upload, attachment, error };
        match result {
            Ok(None) => None,
            Ok(Some(r)) => {
                self.saved.insert(r.path.clone(), r.size);
                Some(reply(Some(r), None))
            }
            Err(e) => {
                if let Some(p) = self.open.remove(&key) {
                    let _ = std::fs::remove_file(&p.staged);
                }
                if !c.done {
                    self.failed.insert(key);
                }
                Some(reply(None, Some(e)))
            }
        }
    }

    fn take(&mut self, workspace: &Path, key: (ClientId, u64), c: &Chunk<'_>) -> Result<Option<MediaRef>, String> {
        let bytes = media::decode(c.data)?;
        if bytes.len() > UPLOAD_CHUNK_BYTES {
            return Err("upload chunk is too big".into());
        }
        if !self.open.contains_key(&key) {
            if c.offset != 0 {
                return Err("upload chunk out of order".into());
            }
            self.start(workspace, key, c)?;
        }
        let p = self.open.get_mut(&key).ok_or("upload vanished")?;
        if c.offset != p.written || c.size != p.size {
            return Err("upload chunk out of order".into());
        }
        let len = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
        let written = p.written.checked_add(len).filter(|w| *w <= p.size).ok_or_else(|| format!("{} is bigger than announced", p.name))?;
        p.file.write_all(&bytes).map_err(|e| format!("can't save {}: {e}", p.name))?;
        p.written = written;
        if !c.done {
            return Ok(None);
        }
        if p.written != p.size {
            return Err(format!("{} arrived incomplete", p.name));
        }
        let p = self.open.remove(&key).ok_or("upload vanished")?;
        finish(workspace, p).map(Some)
    }

    fn start(&mut self, workspace: &Path, key: (ClientId, u64), c: &Chunk<'_>) -> Result<(), String> {
        let name = safe_name(c.name);
        if c.size > MAX_UPLOAD_BYTES {
            return Err(format!("{name} is too big ({}; the limit is {})", media::size_label(c.size), media::size_label(MAX_UPLOAD_BYTES)));
        }
        if self.open.len() >= MAX_OPEN_TOTAL || self.open.keys().filter(|(cl, _)| *cl == key.0).count() >= MAX_OPEN_PER_CLIENT {
            return Err("too many uploads at once; wait for the others to finish".into());
        }
        let dir = sandbox::resolve(workspace, INCOMING_DIR)?;
        std::fs::create_dir_all(&dir.abs).map_err(|e| format!("can't stage the upload: {e}"))?;
        let staged = dir.abs.join(format!("{}-{}.part", key.0, key.1));
        let file = OpenOptions::new().write(true).create(true).truncate(true).open(&staged).map_err(|e| format!("can't stage the upload: {e}"))?;
        self.open.insert(key, Partial { file, staged, name, size: c.size, written: 0 });
        Ok(())
    }

    /// A client went away: drop its unfinished uploads.
    pub fn forget(&mut self, client: ClientId) {
        let keys: Vec<_> = self.open.keys().filter(|(c, _)| *c == client).copied().collect();
        for k in keys {
            if let Some(p) = self.open.remove(&k) {
                let _ = std::fs::remove_file(&p.staged);
            }
        }
        self.failed.retain(|(c, _)| *c != client);
    }

    /// The attachments for a message: only paths that came out of an upload, at most
    /// [`MAX_ATTACHMENTS`], no duplicates.
    pub fn claim(&self, paths: &[String]) -> Result<Vec<MediaRef>, String> {
        let mut out: Vec<MediaRef> = Vec::new();
        for p in paths {
            let size = *self.saved.get(p).ok_or_else(|| format!("{p} isn't an uploaded file; attach it again"))?;
            if !out.iter().any(|r| &r.path == p) {
                out.push(MediaRef::new(p.clone(), size));
            }
        }
        if out.len() > MAX_ATTACHMENTS {
            return Err(format!("at most {MAX_ATTACHMENTS} files per message"));
        }
        Ok(out)
    }
}

/// Move a complete upload into `uploads/` under a name nothing else uses.
fn finish(workspace: &Path, p: Partial) -> Result<MediaRef, String> {
    drop(p.file);
    let result = (|| {
        let dir = sandbox::resolve(workspace, UPLOAD_DIR)?;
        match std::fs::symlink_metadata(&dir.abs) {
            Ok(m) if m.file_type().is_symlink() || !m.is_dir() => return Err(format!("{UPLOAD_DIR} in the workspace is not a folder")),
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => std::fs::create_dir_all(&dir.abs).map_err(|e| format!("can't create {UPLOAD_DIR}: {e}"))?,
            Err(e) => return Err(format!("can't access {UPLOAD_DIR}: {e}")),
        }
        let target = unique_path(&dir.abs, &p.name).ok_or_else(|| format!("too many files called {}", p.name))?;
        // Copy into a file created exclusively (never through a link), then drop the stage.
        let mut out = OpenOptions::new().write(true).create_new(true).open(&target).map_err(|e| format!("can't save {}: {e}", p.name))?;
        let mut src = File::open(&p.staged).map_err(|e| format!("can't save {}: {e}", p.name))?;
        std::io::copy(&mut src, &mut out).map_err(|e| format!("can't save {}: {e}", p.name))?;
        let rel = target.strip_prefix(&dir.root).map(Path::to_path_buf).unwrap_or_else(|_| target.clone());
        Ok(MediaRef::new(rel.to_string_lossy().replace('\\', "/"), p.size))
    })();
    let _ = std::fs::remove_file(&p.staged);
    result
}

/// Move the uploads `attached` from folder `from` (where they waited for a new chat) to the
/// same place in `to`, the folder that chat works in. Only plain files in `uploads/`.
pub fn move_uploads(from: &Path, to: &Path, attached: &[MediaRef]) {
    for a in attached {
        let ok = a
            .path
            .strip_prefix(UPLOAD_DIR)
            .and_then(|r| r.strip_prefix('/'))
            .is_some_and(|name| !name.is_empty() && !name.contains(['/', '\\']) && name != "..");
        if !ok {
            continue;
        }
        let (src, dst) = (from.join(&a.path), to.join(&a.path));
        if !std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_file()) || std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        let moved = std::fs::create_dir_all(to.join(UPLOAD_DIR))
            .and_then(|()| std::fs::rename(&src, &dst).or_else(|_| std::fs::copy(&src, &dst).and_then(|_| std::fs::remove_file(&src))));
        if let Err(e) = moved {
            log::warn!("moving {} into the new chat's folder: {e}", a.path);
        }
    }
}

/// A file name from a client, made safe: last component only, no control or reserved
/// characters, no leading dots, bounded length (keeping the extension).
pub fn safe_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = last.chars().map(|c| if c.is_control() || matches!(c, ':' | '*' | '?' | '"' | '<' | '>' | '|') { ' ' } else { c }).collect();
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let cleaned = cleaned.trim_start_matches(['.', ' ']).trim_end_matches(['.', ' ']).to_owned();
    let name = if cleaned.is_empty() { "file".to_owned() } else { cleaned };
    if name.chars().count() <= MAX_NAME_CHARS {
        return name;
    }
    let (stem, ext) = split_ext(&name);
    let ext: String = ext.chars().take(16).collect();
    let stem: String = stem.chars().take(MAX_NAME_CHARS.saturating_sub(ext.chars().count())).collect();
    format!("{stem}{ext}")
}

/// "a.tar.gz" → ("a.tar", ".gz"); "notes" → ("notes", "").
fn split_ext(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => (name.get(..i).unwrap_or(name), name.get(i..).unwrap_or("")),
        _ => (name, ""),
    }
}

/// `dir/name`, or `dir/name (2).ext`, … — the first that doesn't exist yet.
fn unique_path(dir: &Path, name: &str) -> Option<PathBuf> {
    let (stem, ext) = split_ext(name);
    (1..10_000u32).map(|n| if n == 1 { dir.join(name) } else { dir.join(format!("{stem} ({n}){ext}")) }).find(|p| std::fs::symlink_metadata(p).is_err())
}

/// Charts and images among a tool call's file changes, for its step.
pub fn media_for_changes(changes: &[byob_tools::FileChange], workspace: &Path) -> Vec<MediaRef> {
    let root = workspace.canonicalize().unwrap_or_else(|_| workspace.to_path_buf());
    changes
        .iter()
        .filter_map(|c| match c {
            byob_tools::FileChange::Created(p) | byob_tools::FileChange::Modified(p) | byob_tools::FileChange::Moved { to: p, .. } => Some(p),
            byob_tools::FileChange::Deleted(_) => None,
        })
        .filter_map(|p| {
            let rel = p.strip_prefix(&root).or_else(|_| p.strip_prefix(workspace)).ok()?;
            let r = MediaRef::new(rel.to_string_lossy().replace('\\', "/"), std::fs::metadata(p).map(|m| m.len()).unwrap_or(0));
            (r.kind != MediaKind::File).then_some(r)
        })
        .collect()
}

/// Whether the transcript shows `path` (so a client may fetch it).
pub fn referenced(transcript: &[Entry], path: &str) -> bool {
    transcript.iter().any(|e| e.attachments.iter().any(|a| a.path == path) || e.steps.iter().any(|s| s.media.iter().any(|m| m.path == path)))
}

/// The content behind a media path, for a client. Runs off the engine thread.
pub fn load(workspace: &Path, path: &str) -> MediaContent {
    let error = |message: String| MediaContent::Error { message };
    let file = match sandbox::resolve_follow(workspace, path) {
        Ok(f) => f.abs,
        Err(e) => return error(e),
    };
    match MediaKind::for_path(path) {
        MediaKind::Chart => match read_capped(&file, MAX_CHART_FILE) {
            Ok(bytes) => match byob_protocol::media::ChartSpec::from_json(&String::from_utf8_lossy(&bytes)) {
                Ok(spec) => MediaContent::Chart { spec },
                Err(e) => error(e),
            },
            Err(e) => error(e),
        },
        MediaKind::Image => match image_file(&file, CLIENT_IMAGE_SIDE) {
            Ok((mime, data)) => MediaContent::Image { mime: mime.into(), data: media::encode(&data) },
            Err(e) => error(e),
        },
        MediaKind::File => error("not a chart or image".into()),
    }
}

/// An image file fitted to `side` and [`MAX_IMAGE_BYTES`]: a PNG or JPEG as it is or
/// downscaled, an SVG drawn (see [`byob_tools::svg`]).
fn image_file(file: &Path, side: u32) -> Result<(&'static str, Vec<u8>), String> {
    if byob_tools::svg::is_svg_name(&file.to_string_lossy()) {
        let svg = read_capped(file, byob_tools::svg::MAX_SVG_BYTES as u64)?;
        return byob_tools::svg::render(&svg, side, MAX_IMAGE_BYTES);
    }
    read_capped(file, MAX_IMAGE_FILE).and_then(|b| fit_image(b, side, MAX_IMAGE_BYTES))
}

/// Answer a `GetMedia`: only for paths the transcript shows.
pub fn answer(transcript: &[Entry], workspace: &Path, path: &str) -> MediaContent {
    if referenced(transcript, path) { load(workspace, path) } else { MediaContent::Error { message: "not part of this conversation".into() } }
}

/// One artifact version's bytes for a client: as saved, unless too big for one message —
/// then its type may make it fit (images are downscaled). With `picture` (a client with cap
/// [`byob_protocol::version::CAP_PICTURES`]), also a picture of it if its type draws one
/// (SVG). Runs off the engine thread.
pub fn artifact_for_client(
    types: &byob_tools::ArtifactTypes,
    workspace: &Path,
    chat: &str,
    id: &str,
    version: u32,
    picture: bool,
) -> Result<(Vec<u8>, Option<Picture>), String> {
    let (artifact, bytes) = byob_tools::artifact::read_version(workspace, chat, id, version, byob_tools::artifact::MAX_FILE_BYTES)?;
    let hooks = types.of(&artifact).hooks;
    let drawn = picture.then(|| hooks.picture(&bytes)).flatten().map(|r| match r {
        // Within MAX_PICTURE_BYTES (the hook's promise), else not sent: the frame must hold it.
        Ok(png) if png.len() <= byob_protocol::artifact::MAX_PICTURE_BYTES => Picture { data: Some(media::encode(&png)), error: None },
        Ok(_) => Picture { data: None, error: Some("the picture is too big to send".into()) },
        Err(e) => Picture { data: None, error: Some(e) },
    });
    if bytes.len() <= byob_protocol::artifact::MAX_ARTIFACT_SEND_BYTES {
        return Ok((bytes, drawn));
    }
    let bytes = hooks.shrink_for_client(bytes, byob_protocol::artifact::MAX_ARTIFACT_SEND_BYTES).map_err(|e| format!("{}: {e}", artifact.filename))?;
    Ok((bytes, drawn))
}

fn read_capped(path: &Path, max: u64) -> Result<Vec<u8>, String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let meta = std::fs::metadata(path).map_err(|e| format!("{name}: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{name} is not a file"));
    }
    if meta.len() > max {
        return Err(format!("{name} is too big to show ({})", media::size_label(meta.len())));
    }
    let mut out = Vec::new();
    File::open(path).and_then(|f| f.take(max).read_to_end(&mut out)).map_err(|e| format!("{name}: {e}"))?;
    Ok(out)
}

/// An earlier user message as the model sees it again: the text plus which files came with it.
pub fn with_names(text: &str, attachments: &[MediaRef]) -> String {
    if attachments.is_empty() {
        return text.to_owned();
    }
    let names: Vec<&str> = attachments.iter().map(|a| a.path.as_str()).collect();
    format!("{text}\n\n[Attached: {}]", names.join(", ")).trim_start().to_owned()
}

/// What the model was first sent for a user message beyond what its entry holds: the text,
/// where it isn't the one typed (a `/command`'s expansion, a routine's or a phone's note),
/// and its tables' previews by path, as first made (a table edited since would read
/// differently). Kept so a rebuilt history sends the message as it was.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sent {
    pub text: Option<String>,
    pub previews: BTreeMap<String, String>,
}

impl Sent {
    /// From a stored message.
    pub fn from_store(m: &byob_store::StoredMessage) -> Self {
        let previews = m.attachments.iter().filter_map(|a| Some((a.path.clone(), a.preview.clone()?))).collect();
        Self { text: m.model_content.clone(), previews }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_none() && self.previews.is_empty()
    }
}

/// Attachments made ready for the model, kept by file: images fitted and compressed at the
/// chat's quality (`data:` URLs), and tables' previews. A chat's earlier attachments go along
/// again on every turn, and reading and decoding them each time would be slow; a file changed
/// on disk is read again. Bounded by bytes ([`MAX_READY_BYTES`]), least recently used out
/// first. While a history is rebuilt ([`resend`]), files not kept yet are read only up to
/// [`MAX_REBUILD_READ`] bytes in all; past that they are only named.
#[derive(Default)]
pub struct ModelFiles {
    ready: HashMap<ReadyKey, Ready>,
    /// Keys by when they were last used, oldest first.
    order: BTreeMap<u64, ReadyKey>,
    /// Bytes of everything in `ready`.
    bytes: usize,
    tick: u64,
    /// Bytes that may still be read from disk while rebuilding a history (`None`: no limit).
    allowance: Option<u64>,
    /// Image files (as they are on disk) that couldn't be made ready: they don't count
    /// toward the images shown ([`plan_images`]).
    failed: HashSet<FileKey>,
}

/// A file as it is on disk: path, size, modified time.
type FileKey = (PathBuf, u64, Option<SystemTime>);

/// Most failed image files remembered (past it the list starts over).
const MAX_FAILED: usize = 1024;

/// A file as it is on disk (path, size, modified time), and the form it is made ready in.
type ReadyKey = (PathBuf, u64, Option<SystemTime>, Form);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Form {
    /// An image, at this JPEG quality.
    Image(u8),
    /// A table's preview.
    Table,
}

struct Ready {
    value: String,
    used: u64,
}

/// Most bytes [`ModelFiles`] keeps (an image is up to ~2.5 MB as a `data:` URL).
pub const MAX_READY_BYTES: usize = 32 * 1024 * 1024;
/// Most bytes read from disk for files not kept yet while one history is rebuilt: a long
/// chat, or a tampered one naming many big files, can't stall the engine on every turn.
pub const MAX_REBUILD_READ: u64 = 32 * 1024 * 1024;

/// Why a file wasn't made ready.
enum Unready {
    /// Past [`MAX_REBUILD_READ`] for this rebuild.
    OverBudget,
    Failed(String),
}

impl ModelFiles {
    /// The image at `file` as a `data:` URL for the model.
    fn image(&mut self, file: &Path, quality: u8) -> Result<String, Unready> {
        self.get(file, Form::Image(quality), |file| {
            let (mime, data) = image_file(file, MODEL_IMAGE_SIDE)?;
            Ok(byob_tools::images::compress_data_url(&format!("data:{mime};base64,{}", media::encode(&data)), quality))
        })
    }

    /// The preview of the table at `file` (see [`csv_preview`]).
    fn table(&mut self, file: &Path) -> Result<String, Unready> {
        self.get(file, Form::Table, |file| Ok(csv_preview(file)))
    }

    fn get(&mut self, file: &Path, form: Form, make: impl FnOnce(&Path) -> Result<String, String>) -> Result<String, Unready> {
        let name = || file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let meta = std::fs::metadata(file).map_err(|e| Unready::Failed(format!("{}: {e}", name())))?;
        let key = (file.to_path_buf(), meta.len(), meta.modified().ok(), form);
        self.tick = self.tick.saturating_add(1);
        if let Some(r) = self.ready.get_mut(&key) {
            self.order.remove(&r.used);
            r.used = self.tick;
            let value = r.value.clone();
            self.order.insert(self.tick, key);
            return Ok(value);
        }
        if let Some(left) = self.allowance {
            if meta.len() > left {
                return Err(Unready::OverBudget);
            }
            self.allowance = Some(left.saturating_sub(meta.len()));
        }
        let value = match make(file) {
            Ok(v) => v,
            Err(e) => {
                if matches!(form, Form::Image(_)) {
                    if self.failed.len() >= MAX_FAILED {
                        self.failed.clear();
                    }
                    self.failed.insert((key.0, key.1, key.2));
                }
                return Err(Unready::Failed(e));
            }
        };
        self.keep(key, value.clone());
        Ok(value)
    }

    /// Whether the image at `file` can be shown, as far as can be told without reading it:
    /// it's there, a file, not too big, and didn't fail before.
    fn usable(&self, file: &Path) -> bool {
        std::fs::metadata(file)
            .is_ok_and(|m| m.is_file() && m.len() <= MAX_IMAGE_FILE && !self.failed.contains(&(file.to_path_buf(), m.len(), m.modified().ok())))
    }

    fn keep(&mut self, key: ReadyKey, value: String) {
        if value.len() > MAX_READY_BYTES {
            return;
        }
        while self.bytes.saturating_add(value.len()) > MAX_READY_BYTES {
            let Some((_, oldest)) = self.order.pop_first() else { break };
            if let Some(r) = self.ready.remove(&oldest) {
                self.bytes = self.bytes.saturating_sub(r.value.len());
            }
        }
        self.bytes = self.bytes.saturating_add(value.len());
        self.order.insert(self.tick, key.clone());
        if let Some(old) = self.ready.insert(key, Ready { value, used: self.tick }) {
            self.order.remove(&old.used);
            self.bytes = self.bytes.saturating_sub(old.value.len());
        }
    }
}

/// A user message as the model sees it: text, a note per attached file (CSV: header and
/// first rows), and images as `image_url` parts, in the order attached, at JPEG `quality`.
/// The first `skip` images that could be shown are only named (older ones past the
/// live-image limit, see [`plan_images`]). A table's
/// preview is taken from `previews` (by path) if there, else made and added to it. Used for
/// the new message and again, the same way, for earlier ones when a chat's history is
/// rebuilt, so the request stays what it was. A file that's gone is noted, not an error.
pub fn user_message(
    workspace: &Path,
    text: &str,
    attachments: &[MediaRef],
    previews: &mut BTreeMap<String, String>,
    files: &mut ModelFiles,
    quality: u8,
    skip: usize,
) -> ChatMessage {
    if attachments.is_empty() {
        return ChatMessage::user(text);
    }
    let mut out = text.trim().to_owned();
    let mut urls = Vec::new();
    let mut skip = skip;
    out.push_str("\n\n[The user attached these files; they are saved in the workspace]");
    for a in attachments {
        out.push_str(&format!("\n- {} ({})", a.path, media::size_label(a.size)));
        if a.kind != MediaKind::Image
            && let Some(p) = previews.get(&a.path)
        {
            out.push_str(p);
            continue;
        }
        let file = match sandbox::resolve_follow(workspace, &a.path) {
            Ok(f) => f,
            Err(e) => {
                out.push_str(&format!(" — can't read it: {e}"));
                continue;
            }
        };
        if std::fs::symlink_metadata(&file.abs).is_err() {
            out.push_str(" — no longer in the workspace");
            continue;
        }
        match a.kind {
            MediaKind::Image if skip > 0 && files.usable(&file.abs) => {
                skip = skip.saturating_sub(1);
                out.push_str(" — ");
                out.push_str(NOT_SHOWN);
            }
            MediaKind::Image => match files.image(&file.abs, quality) {
                Ok(url) => {
                    out.push_str(if byob_tools::svg::is_svg_name(&a.path) {
                        " — SVG image, shown below (read_file shows its source)"
                    } else {
                        " — image, shown below"
                    });
                    urls.push(url);
                }
                Err(Unready::OverBudget) => out.push_str(" — image, not shown this time; look at it again if you need it"),
                Err(Unready::Failed(e)) => out.push_str(&format!(" — can't show it: {e}")),
            },
            _ if is_table(&a.path) => match files.table(&file.abs) {
                Ok(preview) => {
                    out.push_str(&preview);
                    previews.insert(a.path.clone(), preview);
                }
                Err(_) => out.push_str(" — table; read it with read_file if you need its contents"),
            },
            _ => out.push_str(" — read it with read_file if you need its contents"),
        }
    }
    ChatMessage::user_with_images(out.trim_start(), urls)
}

/// How an image no longer shown to the model is described, an attachment's or a tool's.
pub const NOT_SHOWN: &str = "image, no longer shown; look at it again if you need it";

/// How many of `count` images, oldest first, go unshown so that at most `max` are shown:
/// none up to `max`; past it the oldest go in steps of half of `max`, so the shown ones
/// drop to about half and the request changes (and the server's prompt cache misses from
/// that message on) only every few images, not with every new one.
pub fn hidden_images(count: usize, max: usize) -> usize {
    if count <= max {
        return 0;
    }
    let step = (max / 2).max(1);
    count.saturating_sub(max).div_ceil(step).saturating_mul(step).min(count)
}

/// The images tools showed in a turn that are still in its messages, by content (a hash of
/// the URL, and how many times). They are kept to their own [`hidden_images`] budget,
/// apart from the earlier messages' attachments, so a tool's image doesn't change (and
/// break the server's prompt cache at) a message from before the turn.
#[derive(Debug, Default)]
pub struct ToolImages(HashMap<u64, usize>);

fn url_hash(url: &str) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    h.finish()
}

impl ToolImages {
    /// `images` were added to the messages.
    pub fn add(&mut self, images: &[String]) {
        for u in images {
            let n = self.0.entry(url_hash(u)).or_default();
            *n = n.saturating_add(1);
        }
    }

    /// Past `max` tool images in `messages`, the oldest go (see [`hidden_images`]), each
    /// leaving a note. Which images are the tools' is told by content; one that's also
    /// attached earlier counts as the tools' only in its newest places.
    pub fn drop_old(&mut self, messages: &mut [ChatMessage], max: usize) {
        let mut owed = self.0.clone();
        // (message, image) of the tools' images, newest first.
        let mut theirs: Vec<(usize, usize, u64)> = Vec::new();
        for (i, m) in messages.iter().enumerate().rev() {
            for (j, u) in m.images.iter().enumerate().rev() {
                let h = url_hash(u);
                if let Some(n) = owed.get_mut(&h).filter(|n| **n > 0) {
                    *n = n.saturating_sub(1);
                    theirs.push((i, j, h));
                }
            }
        }
        let drop = hidden_images(theirs.len(), max);
        let mut doomed: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for (i, j, h) in theirs.iter().rev().take(drop) {
            doomed.entry(*i).or_default().push(*j);
            if let Some(n) = self.0.get_mut(h) {
                *n = n.saturating_sub(1);
            }
        }
        self.0.retain(|_, n| *n > 0);
        for (i, mut js) in doomed {
            let Some(m) = messages.get_mut(i) else { continue };
            js.sort_unstable_by(|a, b| b.cmp(a));
            for j in js {
                if j < m.images.len() {
                    m.images.remove(j);
                    m.content = Some(format!("{}\n[{NOT_SHOWN}]", m.content.take().unwrap_or_default()));
                }
            }
        }
    }
}

/// Which attachment images of a history are only named, by entry, and of the new message
/// (`new`, the last of the history, not saved yet).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct ImagePlan {
    skip: BTreeMap<u64, usize>,
    /// Images of the new message only named.
    pub new: usize,
}

/// The [`ImagePlan`] for a history (`ids` maps its messages to `entries`) and the new
/// message's attachments `new`: of all the images that can be shown, in order, the oldest
/// [`hidden_images`] are only named. An image whose file is gone or can't be shown takes
/// no place. The new message's images are made ready here (they go to the model now).
pub fn plan_images(ids: &[u64], entries: &[Entry], new: &[MediaRef], workspace: &Path, files: &mut ModelFiles, quality: u8, max: usize) -> ImagePlan {
    let images = |atts: &[MediaRef]| -> Vec<PathBuf> {
        atts.iter().filter(|a| a.kind == MediaKind::Image).filter_map(|a| sandbox::resolve_follow(workspace, &a.path).ok()).map(|f| f.abs).collect()
    };
    let mut counts: Vec<(u64, usize)> = Vec::new();
    for id in ids.iter().filter(|id| **id != 0) {
        let Some(e) = entries.iter().find(|e| e.id == *id && e.role == byob_protocol::EntryRole::User && !e.attachments.is_empty()) else { continue };
        counts.push((*id, images(&e.attachments).iter().filter(|f| files.usable(f)).count()));
    }
    let fresh = images(new).iter().filter(|f| files.usable(f) && files.image(f, quality).is_ok()).count();
    let total = counts.iter().map(|(_, n)| *n).sum::<usize>().saturating_add(fresh);
    let mut left = hidden_images(total, max);
    let mut plan = ImagePlan::default();
    for (id, n) in counts {
        let skip = n.min(left);
        left = left.saturating_sub(skip);
        if skip > 0 {
            plan.skip.insert(id, skip);
        }
    }
    plan.new = fresh.min(left);
    plan
}

/// Rebuilt history (`compact::history`, which names earlier attachments only) with each
/// earlier user message that had attachments made again as [`user_message`] made it, from
/// what it was first sent with (`sent`, by entry): its images go to the model again, in
/// order, read from the files saved in the workspace, but for those `shown` only names
/// (see [`plan_images`]). `ids` maps messages to entries. Files not kept in `files` yet are
/// read up to [`MAX_REBUILD_READ`] bytes, the newest messages' first.
#[allow(clippy::too_many_arguments)]
pub fn resend(
    history: &mut [ChatMessage],
    ids: &[u64],
    entries: &[Entry],
    sent: &BTreeMap<u64, Sent>,
    workspace: &Path,
    files: &mut ModelFiles,
    quality: u8,
    shown: &ImagePlan,
) {
    files.allowance = Some(MAX_REBUILD_READ);
    for (m, id) in history.iter_mut().zip(ids).rev() {
        if *id == 0 {
            continue;
        }
        let Some(e) = entries.iter().find(|e| e.id == *id && e.role == byob_protocol::EntryRole::User && !e.attachments.is_empty()) else { continue };
        let first = sent.get(id);
        let text = first.and_then(|s| s.text.as_deref()).unwrap_or(&e.content);
        let mut previews = first.map(|s| s.previews.clone()).unwrap_or_default();
        let skip = shown.skip.get(id).copied().unwrap_or(0);
        *m = user_message(workspace, text, &e.attachments, &mut previews, files, quality, skip);
    }
    files.allowance = None;
}

fn is_table(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".csv") || lower.ends_with(".tsv")
}

/// Header, first rows and row count of a CSV, for the model.
fn csv_preview(path: &Path) -> String {
    let Ok(bytes) = read_capped(path, MAX_UPLOAD_BYTES) else { return String::new() };
    let text = String::from_utf8_lossy(&bytes);
    let rows = text.lines().filter(|l| !l.trim().is_empty()).count().saturating_sub(1);
    let mut head = String::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()).take(PREVIEW_LINES) {
        if head.len().saturating_add(line.len()) > PREVIEW_CHARS {
            head.push_str("…\n");
            break;
        }
        head.push_str(line.trim_end_matches('\r'));
        head.push('\n');
    }
    format!(" — table with {rows} data rows. First lines:\n```csv\n{head}```\nTo chart it, call make_chart with file set to this path.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk<'a>(upload: u64, name: &'a str, size: u64, offset: u64, data: &'a str, done: bool) -> Chunk<'a> {
        Chunk { upload, name, size, offset, data, done }
    }

    fn upload_all(u: &mut Uploads, ws: &Path, client: u64, id: u64, name: &str, bytes: &[u8]) -> ServerMsg {
        let size = bytes.len() as u64;
        let pieces: Vec<&[u8]> = if bytes.is_empty() { vec![&[][..]] } else { bytes.chunks(UPLOAD_CHUNK_BYTES).collect() };
        let mut offset = 0;
        let mut last = None;
        for (i, piece) in pieces.iter().enumerate() {
            let data = media::encode(piece);
            last = u.chunk(ws, client, &chunk(id, name, size, offset, &data, i + 1 == pieces.len()));
            offset += piece.len() as u64;
        }
        last.unwrap()
    }

    fn saved(msg: ServerMsg) -> MediaRef {
        match msg {
            ServerMsg::Uploaded { attachment: Some(a), error: None, .. } => a,
            other => panic!("expected success, got {other:?}"),
        }
    }

    fn failed(msg: ServerMsg) -> String {
        match msg {
            ServerMsg::Uploaded { attachment: None, error: Some(e), .. } => e,
            other => panic!("expected failure, got {other:?}"),
        }
    }

    #[test]
    fn uploads_land_in_uploads_with_safe_unique_names() {
        let d = tempfile::tempdir().unwrap();
        let mut u = Uploads::default();
        let a = saved(upload_all(&mut u, d.path(), 1, 1, "../../sales.csv", b"month,sales\nJan,1\n"));
        assert_eq!(a.path, "uploads/sales.csv");
        assert_eq!(a.size, 18);
        let b = saved(upload_all(&mut u, d.path(), 2, 1, "sales.csv", b"x"));
        assert_eq!(b.path, "uploads/sales (2).csv");
        let c = saved(upload_all(&mut u, d.path(), 1, 2, "/etc/passwd", b"root"));
        assert_eq!(c.path, "uploads/passwd");
        let e = saved(upload_all(&mut u, d.path(), 1, 3, "..", b""));
        assert_eq!(e.path, "uploads/file");
        assert_eq!(std::fs::read(d.path().join("uploads/sales.csv")).unwrap(), b"month,sales\nJan,1\n");
        // the staging folder is left empty
        assert_eq!(std::fs::read_dir(d.path().join(INCOMING_DIR)).unwrap().count(), 0);
        assert_eq!(u.claim(&[a.path.clone(), a.path.clone()]).unwrap(), vec![a]);
        assert!(u.claim(&["notes.md".into()]).is_err());
        assert!(u.claim(&["uploads/../notes.md".into()]).is_err());
    }

    #[test]
    fn multi_chunk_upload() {
        let d = tempfile::tempdir().unwrap();
        let mut u = Uploads::default();
        let big: Vec<u8> = (0..UPLOAD_CHUNK_BYTES * 2 + 17).map(|i| (i % 251) as u8).collect();
        let a = saved(upload_all(&mut u, d.path(), 1, 9, "big.bin", &big));
        assert_eq!(std::fs::read(d.path().join(&a.path)).unwrap(), big);
    }

    #[test]
    fn hostile_uploads_are_refused() {
        let d = tempfile::tempdir().unwrap();
        let mut u = Uploads::default();
        let ok = media::encode(b"abc");
        assert!(failed(u.chunk(d.path(), 1, &chunk(1, "huge.bin", MAX_UPLOAD_BYTES + 1, 0, &ok, false)).unwrap()).contains("too big"));
        // later chunks of a failed upload are dropped silently
        assert!(u.chunk(d.path(), 1, &chunk(1, "huge.bin", MAX_UPLOAD_BYTES + 1, 3, &ok, false)).is_none());
        assert!(failed(u.chunk(d.path(), 1, &chunk(2, "a", 2, 0, &ok, true)).unwrap()).contains("bigger than announced"));
        assert!(failed(u.chunk(d.path(), 1, &chunk(3, "a", 10, 0, &ok, true)).unwrap()).contains("incomplete"));
        assert!(failed(u.chunk(d.path(), 1, &chunk(4, "a", 10, 5, &ok, true)).unwrap()).contains("out of order"));
        assert!(failed(u.chunk(d.path(), 1, &chunk(5, "a", 10, 0, "!!", true)).unwrap()).contains("base64"));
        let too_big_chunk = media::encode(&vec![0; UPLOAD_CHUNK_BYTES + 1]);
        assert!(failed(u.chunk(d.path(), 1, &chunk(6, "a", MAX_UPLOAD_BYTES, 0, &too_big_chunk, false)).unwrap()).contains("chunk is too big"));
        assert!(!d.path().join(UPLOAD_DIR).exists());
        // too many open at once
        for id in 10..10 + MAX_OPEN_PER_CLIENT as u64 {
            assert!(u.chunk(d.path(), 2, &chunk(id, "p", 100, 0, &ok, false)).is_none());
        }
        assert!(failed(u.chunk(d.path(), 2, &chunk(99, "p", 100, 0, &ok, false)).unwrap()).contains("too many"));
        u.forget(2);
        assert_eq!(std::fs::read_dir(d.path().join(INCOMING_DIR)).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[test]
    fn never_saves_through_a_linked_uploads_folder() {
        let outside = tempfile::tempdir().unwrap();
        let d = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join(UPLOAD_DIR)).unwrap();
        let mut u = Uploads::default();
        failed(upload_all(&mut u, d.path(), 1, 1, "x.csv", b"a"));
        assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 0);
    }

    #[test]
    fn names() {
        assert_eq!(safe_name("a/b\\c.txt"), "c.txt");
        assert_eq!(safe_name("..."), "file");
        assert_eq!(safe_name(".bashrc"), "bashrc");
        assert_eq!(safe_name("a\u{0}b:c?.csv"), "a b c .csv");
        let long = format!("{}.csv", "x".repeat(300));
        let s = safe_name(&long);
        assert_eq!(s.chars().count(), MAX_NAME_CHARS);
        assert!(s.ends_with(".csv"));
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        let mut out = Vec::new();
        image::DynamicImage::ImageRgb8(img).write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png).unwrap();
        out
    }

    #[test]
    fn media_is_served_only_when_referenced() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path();
        std::fs::create_dir(ws.join("charts")).unwrap();
        let spec = byob_types::chart::validate(&serde_json::json!({"type": "bar", "x": "m", "series": ["v"], "data": [{"m": "a", "v": 1}]})).unwrap();
        std::fs::write(ws.join("charts/c.chart.json"), spec.to_json()).unwrap();
        std::fs::write(ws.join("plot.png"), png(40, 30)).unwrap();
        std::fs::write(ws.join("secret.png"), png(4, 4)).unwrap();
        let changes = vec![
            byob_tools::FileChange::Created(ws.join("charts/c.chart.json")),
            byob_tools::FileChange::Modified(ws.join("plot.png")),
            byob_tools::FileChange::Created(ws.join("notes.md")),
        ];
        let media = media_for_changes(&changes, ws);
        assert_eq!(
            media.iter().map(|m| (m.kind, m.path.as_str())).collect::<Vec<_>>(),
            vec![(MediaKind::Chart, "charts/c.chart.json"), (MediaKind::Image, "plot.png")]
        );
        let step = byob_protocol::Step {
            id: 1,
            tool: "t".into(),
            title: "t".into(),
            access: byob_protocol::ToolAccess::Read,
            status: byob_protocol::StepStatus::Done,
            detail: String::new(),
            changes: vec![],
            at: 0,
            preview: None,
            media,
            artifacts: vec![],
            delegation: None,
            ask: None,
            views: vec![],
            review: None,
        };
        let entry = Entry {
            id: 0,
            role: byob_protocol::EntryRole::Assistant,
            content: String::new(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats: None,
            steps: vec![step],
            undoable: false,
            undone: false,
            attachments: vec![],
        };
        let t = vec![entry];
        assert_eq!(answer(&t, ws, "charts/c.chart.json"), MediaContent::Chart { spec });
        assert!(matches!(answer(&t, ws, "plot.png"), MediaContent::Image { mime, .. } if mime == "image/png"));
        assert!(matches!(answer(&t, ws, "secret.png"), MediaContent::Error { .. }));
        assert!(matches!(answer(&t, ws, "../etc/passwd"), MediaContent::Error { .. }));
    }

    fn pixel(png: &[u8], x: u32, y: u32) -> [u8; 4] {
        image::load_from_memory(png).unwrap().to_rgba8().get_pixel(x, y).0
    }

    /// An SVG a tool made shows in the chat drawn as a PNG (one that can't be drawn says
    /// why); adopted as an artifact, it comes with a picture only for clients with the cap
    /// (a broken one with the reason, so the client shows the source); attached, the model
    /// sees it drawn and is told where its source is.
    #[test]
    fn svgs_are_drawn_for_clients_and_the_model() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path();
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="4" height="4"><rect width="4" height="4" fill="lime"/></svg>"#;
        std::fs::write(ws.join("dot.svg"), svg).unwrap();
        std::fs::write(ws.join("broken.svg"), "<svg><g></svg>").unwrap();
        let changes = vec![byob_tools::FileChange::Created(ws.join("dot.svg")), byob_tools::FileChange::Created(ws.join("broken.svg"))];
        let made = media_for_changes(&changes, ws);
        assert_eq!(made.iter().map(|m| (m.kind, m.path.as_str())).collect::<Vec<_>>(), vec![(MediaKind::Image, "dot.svg"), (MediaKind::Image, "broken.svg")]);
        let MediaContent::Image { mime, data } = load(ws, "dot.svg") else { panic!("not drawn") };
        assert_eq!(mime, "image/png");
        assert_eq!(pixel(&media::decode(&data).unwrap(), 10, 10), [0, 255, 0, 255]);
        assert!(matches!(load(ws, "broken.svg"), MediaContent::Error { message } if message.contains("not a valid SVG")));

        let refs = byob_tools::artifact::for_call(ws, "c", &[], &made);
        let types = byob_tools::ArtifactTypes::builtin();
        let (bytes, picture) = artifact_for_client(&types, ws, "c", &refs[0].id, 1, true).unwrap();
        assert_eq!(bytes, svg.as_bytes(), "the source, to edit, copy and export");
        let picture = picture.expect("a picture");
        assert_eq!(pixel(&media::decode(&picture.data.unwrap()).unwrap(), 10, 10), [0, 255, 0, 255]);
        let (bytes, picture) = artifact_for_client(&types, ws, "c", &refs[0].id, 1, false).unwrap();
        assert_eq!((bytes.as_slice(), picture), (svg.as_bytes(), None), "no picture for a client without the cap");
        let (bytes, picture) = artifact_for_client(&types, ws, "c", &refs[1].id, 1, true).unwrap();
        let picture = picture.expect("a reason");
        assert_eq!(bytes, b"<svg><g></svg>");
        assert!(picture.data.is_none() && picture.error.as_deref().is_some_and(|e| e.contains("not a valid SVG")), "{picture:?}");
        // Other types have no picture.
        std::fs::write(ws.join("plot.png"), png(4, 4)).unwrap();
        let png_ref = byob_tools::artifact::for_call(ws, "c", &[], &[MediaRef::new("plot.png", 1)]);
        assert_eq!(artifact_for_client(&types, ws, "c", &png_ref[0].id, 1, true).unwrap().1, None);

        let mut files = ModelFiles::default();
        let m = user_message(ws, "what is it", &[MediaRef::new("dot.svg", svg.len() as u64)], &mut BTreeMap::new(), &mut files, 0, 0);
        assert!(m.content.as_deref().unwrap().contains("dot.svg (107 B) — SVG image, shown below (read_file shows its source)"), "{m:?}");
        assert_eq!(m.images.len(), 1);
        assert!(m.images[0].starts_with("data:image/png;base64,"));
    }

    #[test]
    fn big_images_are_downscaled() {
        let (mime, out) = fit_image(png(3000, 1000), 1024, MAX_IMAGE_BYTES).unwrap();
        assert_eq!(mime, "image/jpeg");
        let img = image::load_from_memory(&out).unwrap();
        assert_eq!((img.width(), img.height()), (1024, 341));
        let small = png(10, 10);
        assert_eq!(fit_image(small.clone(), 1024, MAX_IMAGE_BYTES).unwrap(), ("image/png", small));
        assert!(fit_image(b"GIF89a".to_vec(), 1024, MAX_IMAGE_BYTES).is_err());
        assert!(fit_image(b"\x89PNG\r\n\x1a\ngarbage".to_vec(), 1024, MAX_IMAGE_BYTES).is_err());
    }

    #[test]
    fn the_model_hears_about_attachments() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("uploads")).unwrap();
        let csv: String = std::iter::once("month,sales\n".to_owned()).chain((0..50).map(|i| format!("m{i},{i}\n"))).collect();
        std::fs::write(d.path().join("uploads/sales.csv"), &csv).unwrap();
        std::fs::write(d.path().join("uploads/p.png"), png(20, 20)).unwrap();
        let refs = vec![MediaRef::new("uploads/sales.csv", csv.len() as u64), MediaRef::new("uploads/p.png", 10)];
        let mut files = ModelFiles::default();
        let mut previews = BTreeMap::new();
        let m = user_message(d.path(), "chart it", &refs, &mut previews, &mut files, 0, 0);
        let text = m.content.as_deref().unwrap();
        assert!(text.starts_with("chart it\n\n[The user attached"));
        assert!(text.contains("uploads/sales.csv"));
        assert!(text.contains("table with 50 data rows"));
        assert!(text.contains("month,sales\nm0,0\n"));
        assert!(!text.contains("m20,20"));
        assert_eq!(m.images.len(), 1);
        assert!(m.images[0].starts_with("data:image/png;base64,"));
        assert_eq!(previews.keys().collect::<Vec<_>>(), ["uploads/sales.csv"], "the table's preview is handed back to keep");
        assert_eq!(user_message(d.path(), "hi", &[], &mut BTreeMap::new(), &mut files, 0, 0), ChatMessage::user("hi"));
        // Made again later (a rebuilt history), it's the same message; skipped images are only
        // named, and a file that's gone is noted.
        assert_eq!(user_message(d.path(), "chart it", &refs, &mut previews.clone(), &mut files, 0, 0), m);
        let skipped = user_message(d.path(), "chart it", &refs, &mut previews.clone(), &mut files, 0, 1);
        assert!(skipped.images.is_empty() && skipped.content.as_deref().unwrap().contains("uploads/p.png (10 B) — image, no longer shown"));
        std::fs::remove_file(d.path().join("uploads/p.png")).unwrap();
        let gone = user_message(d.path(), "chart it", &refs, &mut previews.clone(), &mut files, 0, 0);
        assert!(gone.images.is_empty() && gone.content.as_deref().unwrap().contains("uploads/p.png (10 B) — no longer in the workspace"), "{gone:?}");
        assert_eq!(with_names("see", &refs[..1]), "see\n\n[Attached: uploads/sales.csv]");
        assert_eq!(with_names("", &refs[..1]), "[Attached: uploads/sales.csv]");
    }

    /// Regression: a table the model edited after it was attached read differently when the
    /// history was rebuilt (its preview was made again from the file), so the request
    /// changed at that message. The preview kept from the first send goes again.
    #[test]
    fn a_table_goes_again_as_first_previewed_after_it_changed() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("uploads")).unwrap();
        std::fs::write(d.path().join("uploads/t.csv"), "a,b\n1,2\n").unwrap();
        let refs = vec![MediaRef::new("uploads/t.csv", 8)];
        let mut files = ModelFiles::default();
        let mut first = BTreeMap::new();
        let m = user_message(d.path(), "look", &refs, &mut first, &mut files, 0, 0);
        std::fs::write(d.path().join("uploads/t.csv"), "x,y,z\n9,9,9\n7,7,7\n").unwrap();
        let entry = Entry { attachments: refs.clone(), ..entry(5, "look") };
        let sent = BTreeMap::from([(5, Sent { text: None, previews: first })]);
        let mut history = vec![ChatMessage::system("sys"), ChatMessage::user("look\n\n[Attached: uploads/t.csv]")];
        resend(&mut history, &[0, 5], &[entry], &sent, d.path(), &mut files, 0, &ImagePlan::default());
        assert_eq!(history[1], m);
    }

    fn entry(id: u64, content: &str) -> Entry {
        Entry {
            id,
            role: byob_protocol::EntryRole::User,
            content: content.into(),
            reasoning: String::new(),
            done: true,
            error: None,
            stats: None,
            steps: vec![],
            undoable: false,
            undone: false,
            attachments: vec![],
        }
    }

    /// Regression: the cache held up to 32 images of up to ~2.5 MB each (~100 MB) and was
    /// cleared all at once when full. It's bounded by bytes now and lets the least recently
    /// used go first.
    #[test]
    fn the_cache_is_bounded_by_bytes_and_drops_the_least_recently_used() {
        let d = tempfile::tempdir().unwrap();
        let names = ["a", "b", "c"];
        for n in names {
            std::fs::write(d.path().join(n), n).unwrap();
        }
        let big = MAX_READY_BYTES / 3 + 1;
        let made = std::cell::Cell::new(0);
        let mut files = ModelFiles::default();
        let get = |files: &mut ModelFiles, n: &str| {
            files
                .get(&d.path().join(n), Form::Table, |_| {
                    made.set(made.get() + 1);
                    Ok(n.repeat(big))
                })
                .ok()
                .unwrap()
        };
        get(&mut files, "a");
        get(&mut files, "b");
        get(&mut files, "a");
        assert_eq!(made.get(), 2);
        get(&mut files, "c");
        assert!(files.bytes <= MAX_READY_BYTES, "{} bytes kept", files.bytes);
        assert_eq!(made.get(), 3);
        get(&mut files, "a");
        assert_eq!(made.get(), 3, "a was used last before c, so it stayed");
        get(&mut files, "b");
        assert_eq!(made.get(), 4, "b was the least recently used, so it went");
        assert_eq!(files.ready.len(), files.order.len());
    }

    /// Regression: rebuilding a history read every earlier table again in full (up to 25 MB
    /// each) and decoded every earlier image, on the engine thread, on every turn. Previews
    /// are kept like images now, and a rebuild reads at most [`MAX_REBUILD_READ`] bytes of
    /// files not kept yet (the newest messages' first); past that a file is only named.
    #[test]
    fn a_rebuild_reads_a_bounded_amount_and_keeps_what_it_read() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join("uploads")).unwrap();
        let size = usize::try_from(MAX_REBUILD_READ).unwrap() / 4 + 1;
        let mut row = "1,2\n".repeat(size / 4 + 1);
        row.insert_str(0, "a,b\n");
        let (mut history, mut ids, mut entries) = (vec![ChatMessage::system("sys")], vec![0], Vec::new());
        for i in 1..=4u64 {
            let path = format!("uploads/t{i}.csv");
            std::fs::write(d.path().join(&path), &row).unwrap();
            entries.push(Entry { attachments: vec![MediaRef::new(path, row.len() as u64)], ..entry(i, "see") });
            history.push(ChatMessage::user("see"));
            ids.push(i);
        }
        let mut files = ModelFiles::default();
        resend(&mut history, &ids, &entries, &BTreeMap::new(), d.path(), &mut files, 0, &ImagePlan::default());
        let texts: Vec<&str> = history[1..].iter().map(|m| m.content.as_deref().unwrap()).collect();
        assert!(texts[0].contains("read it with read_file"), "the oldest is only named: {}", &texts[0][..200.min(texts[0].len())]);
        assert!(texts[1..].iter().all(|t| t.contains("table with")), "the newest three are previewed");
        // What was read is kept: the next rebuild reads only the one left.
        resend(&mut history, &ids, &entries, &BTreeMap::new(), d.path(), &mut files, 0, &ImagePlan::default());
        assert!(history[1..].iter().all(|m| m.content.as_deref().unwrap().contains("table with")));
    }

    #[test]
    fn images_are_hidden_in_steps_of_half_the_limit() {
        let hidden: Vec<usize> = (0..=17).map(|n| hidden_images(n, 8)).collect();
        assert_eq!(hidden, [0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 4, 4, 4, 8, 8, 8, 8, 12]);
        assert_eq!(hidden_images(3, 0), 3);
        assert_eq!(hidden_images(3, 1), 2);
    }

    /// The requests of a chat where each message attaches one image (`uploads/<i>.png`),
    /// turn by turn: `[system, message 1, …, message n]` as sent at turn `n`.
    fn image_chat(ws: &Path, turns: u64, files: &mut ModelFiles) -> Vec<Vec<ChatMessage>> {
        std::fs::create_dir_all(ws.join("uploads")).unwrap();
        let mut entries: Vec<Entry> = Vec::new();
        let mut requests = Vec::new();
        for n in 1..=turns {
            let path = format!("uploads/{n}.png");
            std::fs::write(ws.join(&path), png(2 + n as u32, 2)).unwrap();
            let new = vec![MediaRef::new(path, 10)];
            let ids: Vec<u64> = std::iter::once(0).chain(1..n).chain([0]).collect();
            let mut history: Vec<ChatMessage> = std::iter::once(ChatMessage::system("sys")).chain((1..=n).map(|_| ChatMessage::user("see"))).collect();
            let plan = plan_images(&ids, &entries, &new, ws, files, 0, 8);
            *history.last_mut().unwrap() = user_message(ws, "see", &new, &mut BTreeMap::new(), files, 0, plan.new);
            resend(&mut history, &ids, &entries, &BTreeMap::new(), ws, files, 0, &plan);
            entries.push(Entry { attachments: new, ..entry(n, "see") });
            requests.push(history);
        }
        requests
    }

    /// Regression: past the limit, every new image pushed the oldest shown one out, so each
    /// turn's request changed at an early message (a prompt cache miss from there on, every
    /// time). The oldest go in steps of half the limit: the earlier messages change only
    /// every few images.
    #[test]
    fn past_the_limit_earlier_messages_change_only_every_few_images() {
        let d = tempfile::tempdir().unwrap();
        let requests = image_chat(d.path(), 20, &mut ModelFiles::default());
        let changed: Vec<usize> = requests.windows(2).enumerate().filter(|(_, w)| w[1][..w[0].len()] != w[0][..]).map(|(i, _)| i + 2).collect();
        assert_eq!(changed, [9, 13, 17], "turns whose request changed before the new message");
        for r in &requests {
            let shown: usize = r.iter().map(|m| m.images.len()).sum();
            assert!(shown <= 8 && (r.len() <= 9 || shown >= 5), "{shown} images of {}", r.len() - 1);
        }
    }

    /// Regression: an attached image whose file was gone still took a place among those
    /// shown, so one fewer was shown than could be.
    #[test]
    fn a_gone_image_takes_no_place() {
        let d = tempfile::tempdir().unwrap();
        let ws = d.path();
        std::fs::create_dir_all(ws.join("uploads")).unwrap();
        let mut entries = Vec::new();
        for i in 1..=9u64 {
            let path = format!("uploads/{i}.png");
            std::fs::write(ws.join(&path), png(2 + i as u32, 2)).unwrap();
            entries.push(Entry { attachments: vec![MediaRef::new(path, 10)], ..entry(i, "see") });
        }
        std::fs::remove_file(ws.join("uploads/9.png")).unwrap();
        std::fs::write(ws.join("uploads/8.png"), b"not a picture").unwrap();
        let ids: Vec<u64> = (0..=9).collect();
        let mut files = ModelFiles::default();
        let mut history: Vec<ChatMessage> = std::iter::once(ChatMessage::system("sys")).chain((1..=9).map(|_| ChatMessage::user("see"))).collect();
        // The broken one is found out the first time it's read.
        let plan = plan_images(&ids, &entries, &[], ws, &mut files, 0, 8);
        resend(&mut history, &ids, &entries, &BTreeMap::new(), ws, &mut files, 0, &plan);
        let plan = plan_images(&ids, &entries, &[], ws, &mut files, 0, 8);
        assert_eq!(plan, ImagePlan::default(), "seven images can be shown: none is hidden");
        resend(&mut history, &ids, &entries, &BTreeMap::new(), ws, &mut files, 0, &plan);
        assert_eq!(history.iter().map(|m| m.images.len()).sum::<usize>(), 7);
    }

    /// Tool images are dropped oldest first past the limit, in steps; an earlier message's
    /// attachments stay, even one the same as a tool's image.
    #[test]
    fn old_tool_images_go_and_attachments_stay() {
        let url = |i: usize| format!("data:image/png;base64,{i}");
        let attached = ChatMessage::user_with_images("see", (0..8).map(url).collect());
        let mut messages = vec![ChatMessage::system("sys"), attached.clone()];
        let mut tools = ToolImages::default();
        // The first tool image is the same as an attachment.
        for i in [7, 100, 101, 102, 103, 104, 105, 106, 107] {
            tools.add(&[url(i)]);
            messages.push(ChatMessage::user_with_images("[The image(s) from the tool results above]", vec![url(i)]));
            tools.drop_old(&mut messages, 8);
            assert_eq!(messages[1], attached);
        }
        let shown: Vec<String> = messages[2..].iter().flat_map(|m| m.images.clone()).collect();
        assert_eq!(shown, (103..=107).map(url).collect::<Vec<_>>(), "nine tool images: the oldest four went");
        assert!(messages[2].content.as_deref().unwrap().ends_with(&format!("\n[{NOT_SHOWN}]")));
    }
}
