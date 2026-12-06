//! Companions and rooms (see [`byob_types::companion`]), and the rolling logs kept for each
//! companion.
//!
//! - `<config>/companions.json`: `{"companions": [...], "rooms": [...]}`, synced to every
//!   client. Read leniently like `routines.json`: an entry that can't be read (a hand edit, a
//!   newer build's) is logged and kept aside as it was, written back on save, and the others
//!   load. Written atomically after each change.
//! - [`JsonlLog`]: one JSON value per line, the last `max_lines` kept
//!   (`<data>/companions/<id>/activity.jsonl`, `feedback.jsonl`).

use std::io::Write;
use std::path::{Path, PathBuf};

use byob_types::companion::{self, Companion, MAX_COMPANIONS, MAX_ROOMS, Room};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::files::{load_json, save_json, write_atomic};

fn raw_list<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Vec<Value>, D::Error> {
    match Value::deserialize(d)? {
        Value::Array(items) => Ok(items),
        other => {
            if !other.is_null() {
                log::warn!("byob-store: ignoring a companions list that isn't a list: {other}");
            }
            Ok(Vec::new())
        }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CompanionsFile {
    #[serde(default, deserialize_with = "raw_list")]
    companions: Vec<Value>,
    #[serde(default, deserialize_with = "raw_list")]
    rooms: Vec<Value>,
    #[serde(flatten)]
    extra: Map<String, Value>,
}

/// Every companion and room, in memory; [`Companions::save`] writes them.
#[derive(Debug, Default)]
pub struct Companions {
    file: Option<PathBuf>,
    pub companions: Vec<Companion>,
    pub rooms: Vec<Room>,
    /// Why entries were kept aside when the file was read.
    pub warnings: Vec<String>,
    /// Entries that couldn't be read, kept as they were.
    aside_companions: Vec<Value>,
    aside_rooms: Vec<Value>,
    extra: Map<String, Value>,
}

impl Companions {
    /// Read `companions.json` in config folder `dir` (missing → none). Without `dir`,
    /// everything stays in memory.
    pub fn load(dir: Option<&Path>) -> Self {
        let Some(dir) = dir else { return Self::default() };
        let file = dir.join("companions.json");
        let loaded = load_json::<CompanionsFile>(&file);
        let mut warnings = loaded.warnings;
        let mut value = Self { file: Some(file), extra: loaded.value.extra, ..Self::default() };
        for v in loaded.value.companions {
            let parsed = serde_json::from_value::<Companion>(v.clone()).map_err(|e| e.to_string()).and_then(Companion::validated);
            match parsed {
                Ok(c) if companion::id_ok(&c.id) && value.companion(&c.id).is_none() && value.companions.len() < MAX_COMPANIONS => {
                    value.companions.push(c);
                }
                Ok(c) => {
                    warnings.push(format!("ignoring companion {:?}: its id is missing, repeated or past the limit", c.id));
                    value.aside_companions.push(v);
                }
                Err(e) => {
                    warnings.push(format!("ignoring a companion that can't be read ({e}); it's kept in the file"));
                    value.aside_companions.push(v);
                }
            }
        }
        let known: Vec<String> = value.companions.iter().map(|c| c.id.clone()).collect();
        let known: Vec<&str> = known.iter().map(String::as_str).collect();
        for v in loaded.value.rooms {
            let parsed = serde_json::from_value::<Room>(v.clone()).map_err(|e| e.to_string()).and_then(|r| r.validated(&known));
            match parsed {
                Ok(r) if companion::id_ok(&r.id) && value.room(&r.id).is_none() && value.rooms.len() < MAX_ROOMS => value.rooms.push(r),
                Ok(r) => {
                    warnings.push(format!("ignoring room {:?}: its id is missing, repeated or past the limit", r.id));
                    value.aside_rooms.push(v);
                }
                Err(e) => {
                    warnings.push(format!("ignoring a room that can't be read ({e}); it's kept in the file"));
                    value.aside_rooms.push(v);
                }
            }
        }
        for w in &warnings {
            log::warn!("byob-store: {w}");
        }
        value.warnings = warnings;
        value
    }

    pub fn companion(&self, id: &str) -> Option<&Companion> {
        self.companions.iter().find(|c| c.id == id)
    }

    pub fn companion_mut(&mut self, id: &str) -> Option<&mut Companion> {
        self.companions.iter_mut().find(|c| c.id == id)
    }

    pub fn room(&self, id: &str) -> Option<&Room> {
        self.rooms.iter().find(|r| r.id == id)
    }

    /// Write the file (unreadable entries kept as they were). In memory: nothing to do.
    pub fn save(&self) -> Result<(), String> {
        let Some(file) = &self.file else { return Ok(()) };
        let mut companions: Vec<Value> = self.companions.iter().filter_map(|c| serde_json::to_value(c).ok()).collect();
        companions.extend(self.aside_companions.iter().cloned());
        let mut rooms: Vec<Value> = self.rooms.iter().filter_map(|r| serde_json::to_value(r).ok()).collect();
        rooms.extend(self.aside_rooms.iter().cloned());
        save_json(file, &CompanionsFile { companions, rooms, extra: self.extra.clone() }, None).map_err(|e| e.to_string())
    }
}

/// A rolling log: one JSON value per line, the newest last, at most `max_lines` kept. Without
/// a path it lives in memory. A line that can't be read is skipped, never fatal.
#[derive(Debug, Clone, Default)]
pub struct JsonlLog {
    path: Option<PathBuf>,
    max_lines: usize,
    memory: Vec<Value>,
}

/// Longest line kept (bytes); a longer value isn't written.
pub const MAX_LOG_LINE: usize = 16 * 1024;

impl JsonlLog {
    /// The log at `path` (`None`: in memory), keeping `max_lines`.
    pub fn open(path: Option<PathBuf>, max_lines: usize) -> Self {
        Self { path, max_lines: max_lines.max(1), memory: Vec::new() }
    }

    /// Add `v` at the end; past `max_lines`, the oldest lines go.
    pub fn append(&mut self, v: &Value) -> Result<(), String> {
        let line = serde_json::to_string(v).map_err(|e| e.to_string())?;
        if line.len() > MAX_LOG_LINE {
            return Err(format!("a log entry is limited to {} KB", MAX_LOG_LINE / 1024));
        }
        let Some(path) = &self.path else {
            self.memory.push(v.clone());
            let over = self.memory.len().saturating_sub(self.max_lines);
            self.memory.drain(..over);
            return Ok(());
        };
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("couldn't make {}: {e}", dir.display()))?;
        }
        let mut f = std::fs::OpenOptions::new().create(true).append(true).open(path).map_err(|e| format!("couldn't open {}: {e}", path.display()))?;
        writeln!(f, "{line}").map_err(|e| format!("couldn't write {}: {e}", path.display()))?;
        drop(f);
        // Rolled once it holds a tenth more than it keeps (not rewritten on every line).
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let count = text.lines().count();
        if count > self.max_lines.saturating_add(self.max_lines / 10) {
            let keep: Vec<&str> = text.lines().skip(count.saturating_sub(self.max_lines)).collect();
            let mut out = keep.join("\n");
            out.push('\n');
            write_atomic(path, out.as_bytes(), None).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Put `v` in place of the newest value `which` picks (false: none did).
    pub fn replace_last(&mut self, which: impl Fn(&Value) -> bool, v: &Value) -> Result<bool, String> {
        let line = serde_json::to_string(v).map_err(|e| e.to_string())?;
        if line.len() > MAX_LOG_LINE {
            return Err(format!("a log entry is limited to {} KB", MAX_LOG_LINE / 1024));
        }
        let Some(path) = &self.path else {
            let Some(slot) = self.memory.iter_mut().rev().find(|x| which(x)) else { return Ok(false) };
            *slot = v.clone();
            return Ok(true);
        };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let mut lines: Vec<String> = text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect();
        let Some(slot) = lines.iter_mut().rev().find(|l| serde_json::from_str::<Value>(l).is_ok_and(|x| which(&x))) else { return Ok(false) };
        *slot = line;
        let mut out = lines.join("\n");
        out.push('\n');
        write_atomic(path, out.as_bytes(), None).map_err(|e| e.to_string())?;
        Ok(true)
    }

    /// Every value, oldest first (at most `max_lines`).
    pub fn all(&self) -> Vec<Value> {
        let Some(path) = &self.path else { return self.memory.clone() };
        let text = std::fs::read_to_string(path).unwrap_or_default();
        let values: Vec<Value> = text.lines().filter(|l| !l.trim().is_empty()).filter_map(|l| serde_json::from_str(l).ok()).collect();
        let over = values.len().saturating_sub(self.max_lines);
        values.into_iter().skip(over).collect()
    }

    /// The last `n` values, newest first; with `before`, only those whose `at` (ms) is
    /// earlier (the next page back).
    pub fn read_last(&self, n: usize, before: Option<i64>) -> Vec<Value> {
        self.all().into_iter().rev().filter(|v| before.is_none_or(|b| v.get("at").and_then(Value::as_i64).is_some_and(|at| at < b))).take(n).collect()
    }

    /// Whether it was ever written (in memory: always, as it starts with its owner).
    pub fn exists(&self) -> bool {
        self.path.as_ref().is_none_or(|p| p.exists())
    }

    /// Keep only the values `keep` says; how many went.
    pub fn retain(&mut self, keep: impl Fn(&Value) -> bool) -> Result<usize, String> {
        let Some(path) = &self.path else {
            let before = self.memory.len();
            self.memory.retain(|v| keep(v));
            return Ok(before.saturating_sub(self.memory.len()));
        };
        let Ok(text) = std::fs::read_to_string(path) else { return Ok(0) };
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        // A line that can't be read stays (it's skipped when read, as ever).
        let kept: Vec<&str> = lines.iter().copied().filter(|l| serde_json::from_str::<Value>(l).map_or(true, |v| keep(&v))).collect();
        let gone = lines.len().saturating_sub(kept.len());
        if gone > 0 {
            let mut out = kept.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            write_atomic(path, out.as_bytes(), None).map_err(|e| e.to_string())?;
        }
        Ok(gone)
    }

    /// Delete the log.
    pub fn clear(&mut self) {
        self.memory.clear();
        if let Some(path) = &self.path
            && let Err(e) = std::fs::remove_file(path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("byob-store: couldn't delete {}: {e}", path.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use byob_types::companion::Goal;

    fn wren(id: &str) -> Companion {
        Companion { id: id.into(), name: format!("Wren {id}"), goals: vec![Goal { text: "Watch the mail".into(), ..Goal::default() }], ..Companion::default() }
    }

    #[test]
    fn saves_and_reloads() {
        let d = tempfile::tempdir().unwrap();
        let mut c = Companions::load(Some(d.path()));
        assert!(c.companions.is_empty());
        c.companions.push(wren("wren").validated().unwrap());
        c.rooms.push(Room { id: "garden".into(), name: "Garden".into(), members: vec!["wren".into()], ..Room::default() });
        c.save().unwrap();
        let back = Companions::load(Some(d.path()));
        assert_eq!(back.companions, c.companions);
        assert_eq!(back.room("garden").unwrap().lead.as_deref(), Some("wren"));
        assert!(Companions::load(None).save().is_ok(), "in memory");
    }

    /// One bad entry (a hand edit, a newer build's) doesn't lose the others, and is kept in
    /// the file when byob saves.
    #[test]
    fn a_corrupt_entry_is_kept_aside_and_the_rest_load() {
        let d = tempfile::tempdir().unwrap();
        let good = serde_json::to_value(wren("good")).unwrap();
        let text = serde_json::json!({"companions": [
            {"id": "broken", "name": 5},
            good.clone(),
            {"id": "noname", "name": ""},
            good,
        ], "rooms": [{"id": "r", "name": "R", "members": ["nobody"]}], "future": 1});
        std::fs::write(d.path().join("companions.json"), text.to_string()).unwrap();
        let mut loaded = Companions::load(Some(d.path()));
        assert_eq!(loaded.companions.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["good"]);
        assert!(loaded.rooms.is_empty());
        assert_eq!(loaded.warnings.len(), 4, "{:?}", loaded.warnings);
        loaded.companions.push(wren("new").validated().unwrap());
        loaded.save().unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(d.path().join("companions.json")).unwrap()).unwrap();
        assert_eq!(saved["companions"].as_array().unwrap().len(), 5, "the unreadable ones are kept");
        assert_eq!(saved["rooms"].as_array().unwrap().len(), 1);
        assert_eq!(saved["future"], 1);
        std::fs::write(d.path().join("companions.json"), "{not json").unwrap();
        let l = Companions::load(Some(d.path()));
        assert!(l.companions.is_empty() && !l.warnings.is_empty());
    }

    #[test]
    fn jsonl_logs_roll_at_their_max() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("wren").join("activity.jsonl");
        let mut log = JsonlLog::open(Some(path.clone()), 20);
        for i in 0..50i64 {
            log.append(&serde_json::json!({"at": i, "title": format!("t{i}")})).unwrap();
        }
        let all = log.all();
        assert_eq!(all.len(), 20);
        assert_eq!(all[0]["at"], 30);
        assert!(std::fs::read_to_string(&path).unwrap().lines().count() <= 22, "rolled on disk");
        let last = log.read_last(3, None);
        assert_eq!(last.iter().map(|v| v["at"].as_i64().unwrap()).collect::<Vec<_>>(), [49, 48, 47]);
        let page = log.read_last(2, Some(40));
        assert_eq!(page.iter().map(|v| v["at"].as_i64().unwrap()).collect::<Vec<_>>(), [39, 38]);
        // a damaged line is skipped
        let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
        writeln!(f, "{{not json").unwrap();
        assert_eq!(log.read_last(1, None)[0]["at"], 49);
        assert!(log.append(&Value::String("x".repeat(MAX_LOG_LINE))).is_err());
        let mut mem = JsonlLog::open(None, 3);
        for i in 0..5 {
            mem.append(&serde_json::json!({"at": i})).unwrap();
        }
        assert_eq!(mem.read_last(10, None).len(), 3);
        log.clear();
        assert!(!path.exists());
    }

    /// Some lines go (what came of a deleted chat); a log emptied that way still exists, so
    /// it isn't mistaken for one never written.
    #[test]
    fn jsonl_logs_drop_lines_and_remember_they_were_written() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("wren").join("found.jsonl");
        let mut log = JsonlLog::open(Some(path.clone()), 20);
        assert!(!log.exists());
        for (i, chat) in ["a", "b", "a"].iter().enumerate() {
            log.append(&serde_json::json!({"at": i, "chat": chat})).unwrap();
        }
        assert_eq!(log.retain(|v| v["chat"] != "a").unwrap(), 2);
        assert_eq!(log.all().iter().map(|v| v["at"].as_i64().unwrap()).collect::<Vec<_>>(), [1]);
        assert_eq!(log.retain(|v| v["chat"] != "b").unwrap(), 1);
        assert!(log.all().is_empty() && log.exists(), "emptied, not gone");
        let mut mem = JsonlLog::open(None, 3);
        mem.append(&serde_json::json!({"chat": "a"})).unwrap();
        assert_eq!(mem.retain(|v| v["chat"] != "a").unwrap(), 1);
        assert!(mem.all().is_empty() && mem.exists());
    }
}
