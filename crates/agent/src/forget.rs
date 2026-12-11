//! What deleting a chat takes with it beyond the store: the files only it used.
//!
//! Its uploads go (a chat without a project: its whole `uploads/` folder; a project's chat:
//! the files it attached that no other chat of that folder attached), its plan file, and the
//! backups its replies' undo journals kept (`.byob/undo/<entry>-…`).
//! Removing a project deletes its chats but none of these: the project's folder and its files
//! stay as they are.
//! What it made (artifacts) stays on purpose: the Library shows them as from a deleted chat.

use std::collections::BTreeSet;
use std::path::Path;

use byob_store::{ChatStore, StoredMessage};

use crate::attachments::UPLOAD_DIR;

/// Workspace-relative paths of the uploaded files attached to `messages`.
pub(crate) fn attached_uploads(messages: &[StoredMessage]) -> BTreeSet<String> {
    messages.iter().flat_map(|m| m.attachments.iter()).map(|a| a.path.clone()).filter(|p| is_upload(p)).collect()
}

/// `uploads/<name>`: a plain path inside the upload folder (nothing that climbs out).
fn is_upload(path: &str) -> bool {
    let Some(rest) = path.strip_prefix(UPLOAD_DIR).and_then(|r| r.strip_prefix('/')) else { return false };
    !rest.is_empty() && !rest.contains('\\') && rest.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
}

/// The uploads other chats working in `folder` (all but `except`) attached.
pub(crate) fn uploads_in_use(store: &dyn ChatStore, folder: &Path, except: &str) -> Result<BTreeSet<String>, String> {
    let mut used = BTreeSet::new();
    let mut after = None;
    loop {
        let page = store.list_chats(byob_store::MAX_PAGE, after.as_ref()).map_err(|e| e.to_string())?;
        for c in page.chats.iter().filter(|c| c.id != except && c.workspace == folder) {
            used.extend(attached_uploads(&store.messages(&c.id).map_err(|e| e.to_string())?));
        }
        match page.next {
            Some(n) if !page.chats.is_empty() => after = Some(n),
            _ => return Ok(used),
        }
    }
}

/// Remove uploaded files `paths` of `folder`. Only regular files inside its upload folder
/// go (a link is removed itself, never followed).
pub(crate) fn remove_uploads(folder: &Path, paths: &BTreeSet<String>) {
    for p in paths.iter().filter(|p| is_upload(p)) {
        let file = folder.join(p);
        // The upload folder itself must be a real folder in the workspace.
        let dir_ok = std::fs::symlink_metadata(folder.join(UPLOAD_DIR)).is_ok_and(|m| m.is_dir());
        let parent_ok = file.parent().and_then(|d| std::fs::symlink_metadata(d).ok()).is_some_and(|m| m.is_dir());
        if !dir_ok || !parent_ok {
            continue;
        }
        match std::fs::symlink_metadata(&file) {
            Ok(m) if m.is_file() || m.file_type().is_symlink() => {
                if let Err(e) = std::fs::remove_file(&file) {
                    log::warn!("removing the upload {}: {e}", file.display());
                }
            }
            _ => {}
        }
    }
}

/// Remove the whole upload folder of a chat's own folder (a chat without a project).
pub(crate) fn remove_upload_folder(folder: &Path) {
    let dir = folder.join(UPLOAD_DIR);
    let removed = match std::fs::symlink_metadata(&dir) {
        Ok(m) if m.file_type().is_symlink() => std::fs::remove_file(&dir),
        Ok(m) if m.is_dir() => std::fs::remove_dir_all(&dir),
        _ => Ok(()),
    };
    if let Err(e) = removed {
        log::warn!("removing {}: {e}", dir.display());
    }
}

/// Remove the undo backups of a chat's replies in `folder`: the whole undo folder of a chat's
/// own folder (`whole`), else the backup folders named after its messages
/// (`<entry>-<started ms>…` for a turn, `<entry>-c<step>` for a call run beside it) that were
/// made after the message (message ids can come round again with the plain-files store).
pub(crate) fn remove_undo_backups(folder: &Path, whole: bool, messages: &[StoredMessage]) {
    let dir = folder.join(byob_tools::undo::UNDO_DIR);
    // The undo folder must be a real folder in the workspace (a link is never followed).
    if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return;
    }
    if whole {
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            log::warn!("removing {}: {e}", dir.display());
        }
        return;
    }
    let since: std::collections::BTreeMap<i64, i64> = messages.iter().map(|m| (m.id.0, m.created_at.saturating_sub(60_000))).collect();
    let Ok(entries) = std::fs::read_dir(&dir) else { return };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some((id, rest)) = name.split_once('-') else { continue };
        let Some(&after) = id.parse::<i64>().ok().and_then(|id| since.get(&id)) else { continue };
        let ours = match rest.strip_prefix('c') {
            Some(step) => !step.is_empty() && step.bytes().all(|b| b.is_ascii_digit()),
            None => {
                let ms: String = rest.chars().take_while(char::is_ascii_digit).collect();
                ms.parse::<i64>().is_ok_and(|ms| ms >= after)
            }
        };
        if ours
            && e.file_type().is_ok_and(|t| t.is_dir())
            && let Err(err) = std::fs::remove_dir_all(e.path())
        {
            log::warn!("removing {}: {err}", e.path().display());
        }
    }
}

/// Remove chat `chat`'s plan file in `folder`.
pub(crate) fn remove_plan(folder: &Path, chat: &str) {
    if let Some(path) = byob_tools::plan::plan_path(folder, chat) {
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => log::warn!("removing {}: {e}", path.display()),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_paths_in_the_upload_folder_are_uploads() {
        assert!(is_upload("uploads/photo.png") && is_upload("uploads/a b (2).csv"));
        for bad in ["uploads", "uploads/", "uploads/../secret", "uploads/./x", "notes/x.md", "uploadsx/y", "uploads//x", "uploads/a\\..\\b"] {
            assert!(!is_upload(bad), "{bad}");
        }
    }

    #[test]
    fn removing_uploads_never_reaches_outside() {
        let d = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(d.path().join(UPLOAD_DIR)).unwrap();
        std::fs::write(d.path().join("uploads/mine.txt"), "x").unwrap();
        std::fs::write(d.path().join("uploads/theirs.txt"), "x").unwrap();
        std::fs::write(outside.path().join("keep.txt"), "x").unwrap();
        let paths: BTreeSet<String> = ["uploads/mine.txt", "uploads/../keep.txt", "uploads/missing.txt"].iter().map(|s| (*s).to_owned()).collect();
        remove_uploads(d.path(), &paths);
        assert!(!d.path().join("uploads/mine.txt").exists());
        assert!(d.path().join("uploads/theirs.txt").exists());
        assert!(outside.path().join("keep.txt").exists());
    }
}
