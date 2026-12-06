//! Companions: named helpers that live in byob and keep working toward goals the user gives
//! them while byob runs ("Wren: keeps an eye on the garden club mail and my reading list,
//! checks in every morning"). Each has a look, a persona (`about`), goals, a computer of its
//! own (a project), a home chat, and what it may do when it works on its own.
//!
//! The engine keeps companions and rooms in `<config>/companions.json`; clients get them over
//! the protocol (cap `companions`). Everything here is untrusted when it arrives (a client's
//! save, a model's tool call, a hand edit): [`Companion::validated`] and [`Room::validated`]
//! trim, cap and refuse what doesn't fit.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::Approvals;

/// The one place for the feature's user-visible names (so a rename is one edit).
pub mod words {
    pub const ONE: &str = "companion";
    pub const MANY: &str = "companions";
    pub const TITLE_ONE: &str = "Companion";
    pub const TITLE_MANY: &str = "Companions";
    pub const ROOM: &str = "room";
    pub const TITLE_ROOM: &str = "Room";
    /// How a companion is doing, as the window, the sidebar and the tray say it.
    pub const WORKING_ON: &str = "Working on";
    pub const WORKING: &str = "Working";
    pub const WAITING: &str = "Waiting for you";
    pub const NEEDS_YOU: &str = "Needs you";
    /// It asked the user a question that's still open.
    pub const ASKS: &str = "Asks you";
    pub const RESTING: &str = "Resting";
    pub const PAUSED: &str = "Paused";
    pub const QUIET: &str = "Quiet hours";
    /// The parts of a companion's page: what waits for you, what it found, what it does next,
    /// and everything it did.
    pub const FOUND: &str = "Found for you";
    pub const UP_NEXT: &str = "Up next";
    pub const HISTORY: &str = "Everything it did";
}

/// Most companions one byob keeps.
pub const MAX_COMPANIONS: usize = 16;
/// The field of a saved companion's `extra` that sets its check-in: `"HH:MM"` (daily, in its
/// zone) or `null` for none. The engine moves (or makes, or deletes) its Check-in watch and
/// doesn't keep the field; without it a new companion checks in at 08:00.
pub const CHECK_IN_FIELD: &str = "check_in";
/// Most goals of one companion.
pub const MAX_GOALS: usize = 12;
/// Longest `about` (bytes).
pub const MAX_ABOUT_BYTES: usize = 4096;
/// Longest tagline (characters); a longer one is cut.
pub const MAX_TAGLINE_CHARS: usize = 100;
/// Most rooms.
pub const MAX_ROOMS: usize = 32;
/// Most companions in one room.
pub const MAX_ROOM_MEMBERS: usize = 6;
/// Most "Always for <name>" grants of one companion.
pub const MAX_GRANTS: usize = 64;
/// Longest name (characters).
pub const MAX_NAME_CHARS: usize = 40;
/// Longest goal text (characters).
pub const MAX_GOAL_CHARS: usize = 500;
/// Longest goal progress note (characters).
pub const MAX_PROGRESS_CHARS: usize = 1000;
/// Longest id (companion, room, goal).
pub const MAX_ID_CHARS: usize = 64;
/// Most ways to reach the user.
pub const MAX_CHANNELS: usize = 8;
/// Most wakes a day a budget allows.
pub const MAX_WAKES_PER_DAY: u32 = 96;
/// Wakes a day when the budget doesn't say.
pub const DEFAULT_WAKES_PER_DAY: u32 = 12;
/// Shortest and longest work of one wake (minutes), and the default.
pub const MIN_RUN_MINUTES: u32 = 5;
pub const MAX_RUN_MINUTES: u32 = 60;
pub const DEFAULT_RUN_MINUTES: u32 = 20;
/// Most runs a day of its own work a paid endpoint's budget allows, and the default.
pub const MAX_WORK_RUNS: u32 = 200;
pub const DEFAULT_WORK_RUNS: u32 = 6;
/// Fewest, most and default tokens a day of its own work on a paid endpoint.
pub const MIN_WORK_TOKENS: u64 = 10_000;
pub const MAX_WORK_TOKENS: u64 = 50_000_000;
pub const DEFAULT_WORK_TOKENS: u64 = 300_000;
/// Most items on a companion's agenda (done and dropped ones included; the oldest of those go
/// first).
pub const MAX_AGENDA: usize = 24;
/// Longest agenda item title, why and findings (characters).
pub const MAX_AGENDA_TITLE_CHARS: usize = 200;
pub const MAX_AGENDA_WHY_CHARS: usize = 600;
pub const MAX_AGENDA_FINDINGS_CHARS: usize = 2000;
/// The icon a new companion gets.
pub const DEFAULT_ICON: &str = "sparkle";
/// Longest glyph (initials or an emoji), in graphemes.
pub const MAX_GLYPH_GRAPHEMES: usize = 2;
/// Reach the user with a desktop notification.
pub const CHANNEL_DESKTOP: &str = crate::routine::CHANNEL_DESKTOP;
/// Reach the user on My phone.
pub const CHANNEL_PHONE: &str = crate::channel::CHANNEL_PHONE;

fn yes() -> bool {
    true
}

fn read_only() -> Approvals {
    Approvals::ReadOnly
}

fn desktop() -> Vec<String> {
    vec![CHANNEL_DESKTOP.to_owned()]
}

fn default_quiet() -> Option<Quiet> {
    Some(Quiet::default())
}

fn default_icon() -> String {
    DEFAULT_ICON.to_owned()
}

/// A companion.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Companion {
    /// `[a-z0-9-]`, made by the engine for new companions.
    #[serde(default)]
    pub id: String,
    /// 1 to [`MAX_NAME_CHARS`] characters, unique (case-insensitively).
    pub name: String,
    #[serde(default)]
    pub look: Look,
    /// Who it is, what it's for and how it talks (the persona), at most [`MAX_ABOUT_BYTES`].
    #[serde(default)]
    pub about: String,
    /// What it's for in one short line, for the user to read under its name ("Keeps an eye
    /// on the garden club mail"), at most [`MAX_TAGLINE_CHARS`]; empty: one made from
    /// `about` ([`Companion::line`]). The persona stays in `about`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub tagline: String,
    #[serde(default)]
    pub goals: Vec<Goal>,
    /// Its computer: the project (workspace id) it works in; the engine makes one when
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Its home chat; made by the engine (again, if deleted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub home: Option<String>,
    /// The model profile it uses; `None`: its project's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What it may do without asking when you talk to it; `None`: as the chat's settings say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attended: Option<Approvals>,
    /// What it may do without asking when it works on its own (default Read only; never
    /// Never ask: that becomes Work freely).
    #[serde(default = "read_only")]
    pub unattended: Approvals,
    /// "Always for <name>": tools its own work may use without asking.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    /// How it reaches the user (`desktop`, `phone`).
    #[serde(default = "desktop")]
    pub channels: Vec<String>,
    /// Hours it keeps quiet (no notifications, no wakes of its own); `None`: never quiet.
    #[serde(default = "default_quiet")]
    pub quiet: Option<Quiet>,
    #[serde(default)]
    pub budget: Budget,
    /// How often it works on its own agenda; `None`: [`Pace::Always`] on a free endpoint
    /// ([`crate::free_endpoint`]), [`Pace::Few`] on a paid one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace: Option<Pace>,
    /// "Learn from my chats": it may read the titles and openings of your recent ordinary
    /// chats (never deleted ones, never other companions' work) to propose its own work.
    #[serde(default = "yes")]
    pub learn_chats: bool,
    /// `false`: paused (no wakes at all).
    #[serde(default = "yes")]
    pub awake: bool,
    /// Milliseconds since the epoch; set by the engine.
    #[serde(default)]
    pub created_at: i64,
    /// Fields a newer byob (or a plugin) wrote, kept as they were.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for Companion {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            look: Look::default(),
            about: String::new(),
            tagline: String::new(),
            goals: Vec::new(),
            project: None,
            home: None,
            model: None,
            attended: None,
            unattended: Approvals::ReadOnly,
            grants: Vec::new(),
            channels: desktop(),
            quiet: default_quiet(),
            budget: Budget::default(),
            pace: None,
            learn_chats: true,
            awake: true,
            created_at: 0,
            extra: Map::new(),
        }
    }
}

/// How it looks: an icon from byob's set, a color, a shape, and optional initials or an emoji.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Look {
    /// A Phosphor or lucide icon name.
    #[serde(default = "default_icon")]
    pub icon: String,
    /// `#rrggbb`, or empty for one made from the name ([`derived_color`]).
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub shape: Shape,
    /// Initials or an emoji, at most [`MAX_GLYPH_GRAPHEMES`] graphemes; empty: the icon.
    #[serde(default)]
    pub glyph: String,
}

impl Default for Look {
    fn default() -> Self {
        Self { icon: default_icon(), color: String::new(), shape: Shape::default(), glyph: String::new() }
    }
}

/// The avatar's outline.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Shape {
    #[default]
    Circle,
    Squircle,
    Hexagon,
    Blob,
    /// A shape a newer byob wrote.
    #[serde(other)]
    Other,
}

/// One goal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Goal {
    /// Made by the engine (`g1`, `g2`, …) when empty.
    #[serde(default)]
    pub id: String,
    pub text: String,
    #[serde(default)]
    pub status: GoalStatus,
    /// Where it stands, in the companion's words (it writes this with `update_goal`).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub progress: String,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    #[default]
    Active,
    Done,
    Paused,
    #[serde(other)]
    Other,
}

impl GoalStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Done => "done",
            Self::Paused => "paused",
            Self::Other => "unknown",
        }
    }
}

/// Quiet hours: from `from` to `to` (24-hour `HH:MM`, may wrap past midnight) in `zone` (an
/// IANA zone; `None`: the user's).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quiet {
    pub from: String,
    pub to: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
}

impl Default for Quiet {
    fn default() -> Self {
        Self { from: "22:00".into(), to: "07:00".into(), zone: None }
    }
}

impl Quiet {
    /// Whether `minute` (minutes since local midnight) is inside the quiet hours.
    pub fn covers(&self, minute: u32) -> bool {
        let (Some(from), Some(to)) = (hh_mm(&self.from), hh_mm(&self.to)) else { return false };
        match from.cmp(&to) {
            std::cmp::Ordering::Less => (from..to).contains(&minute),
            std::cmp::Ordering::Greater => minute >= from || minute < to,
            std::cmp::Ordering::Equal => false,
        }
    }
}

/// `HH:MM` as minutes since midnight.
pub fn hh_mm(s: &str) -> Option<u32> {
    let (h, m) = s.trim().split_once(':')?;
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60 && s.trim().len() <= 5).then_some(h * 60 + m)
}

/// How much it may do on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    /// Most wakes in a day (1 to [`MAX_WAKES_PER_DAY`]); beyond it a wake is skipped.
    #[serde(default = "default_wakes")]
    pub wakes_per_day: u32,
    /// Most minutes one wake works ([`MIN_RUN_MINUTES`] to [`MAX_RUN_MINUTES`]); time
    /// waiting for an approval doesn't count.
    #[serde(default = "default_minutes")]
    pub run_minutes: u32,
    /// On a paid endpoint: most runs of its own work in a day (1 to [`MAX_WORK_RUNS`]).
    /// Check-ins and watches count against `wakes_per_day` instead.
    #[serde(default = "default_work_runs")]
    pub work_runs: u32,
    /// On a paid endpoint: most tokens (prompt and reply) its own work uses in a day.
    #[serde(default = "default_work_tokens")]
    pub work_tokens: u64,
}

fn default_wakes() -> u32 {
    DEFAULT_WAKES_PER_DAY
}

fn default_minutes() -> u32 {
    DEFAULT_RUN_MINUTES
}

fn default_work_runs() -> u32 {
    DEFAULT_WORK_RUNS
}

fn default_work_tokens() -> u64 {
    DEFAULT_WORK_TOKENS
}

impl Default for Budget {
    fn default() -> Self {
        Self { wakes_per_day: DEFAULT_WAKES_PER_DAY, run_minutes: DEFAULT_RUN_MINUTES, work_runs: DEFAULT_WORK_RUNS, work_tokens: DEFAULT_WORK_TOKENS }
    }
}

/// How often a companion works on its own agenda between check-ins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pace {
    /// Back to back, with a short rest between runs (the default on a free endpoint).
    Always,
    /// A few times a day (the default on a paid endpoint).
    Few,
    /// Only its check-ins, watches and what's handed to it: no work of its own.
    CheckIns,
    #[serde(other)]
    Other,
}

impl Pace {
    pub const ALL: [Self; 3] = [Self::Always, Self::Few, Self::CheckIns];

    pub fn label(self) -> &'static str {
        match self {
            Self::Always => "Always working",
            Self::Few => "A few times a day",
            Self::CheckIns | Self::Other => "Only check-ins and watches",
        }
    }

    /// The pace `chosen` (`None`: the default) on an endpoint that is `free` or not.
    pub fn effective(chosen: Option<Self>, free: bool) -> Self {
        match chosen {
            Some(Self::Other) => Self::CheckIns,
            Some(p) => p,
            None if free => Self::Always,
            None => Self::Few,
        }
    }
}

/// One item of a companion's agenda: work it set itself (or you gave it), why, and what it
/// found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgendaItem {
    /// `a1`, `a2`, … (made by the engine).
    pub id: String,
    pub title: String,
    /// Why it's worth doing: which goal, note or chat of yours it serves.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub why: String,
    #[serde(default)]
    pub status: AgendaStatus,
    /// Where it came from: `goal`, `chat`, `memory`, `self`, `user` (open).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub from: String,
    /// The chat of yours it came from (deleting that chat drops the item).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    /// What it found so far, in its words.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub findings: String,
    /// How many runs worked on it.
    #[serde(default)]
    pub runs: u32,
    /// How its last run on it ended, in plain words (byob's note: "Stopped so your turn could
    /// go first", or its last line), so the next run carries on from there.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub last_run: String,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgendaStatus {
    /// Waiting its turn.
    #[default]
    Open,
    /// Being worked on (across runs).
    Doing,
    Done,
    /// Given up, by it or by you.
    Dropped,
    #[serde(other)]
    Other,
}

impl AgendaStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Doing => "doing",
            Self::Done => "done",
            Self::Dropped => "dropped",
            Self::Other => "unknown",
        }
    }

    /// Still to be worked on.
    pub fn open(self) -> bool {
        matches!(self, Self::Open | Self::Doing)
    }
}

/// A room: several companions and the user in one chat.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Room {
    #[serde(default)]
    pub id: String,
    pub name: String,
    /// Companion ids, at most [`MAX_ROOM_MEMBERS`].
    #[serde(default)]
    pub members: Vec<String>,
    /// Who answers when nobody is @mentioned (a member).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// Its chat; made by the engine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<String>,
    #[serde(default)]
    pub created_at: i64,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// `[a-z0-9-]`, 1 to [`MAX_ID_CHARS`].
pub fn id_ok(id: &str) -> bool {
    (1..=MAX_ID_CHARS).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// A new id from a name: `wren`, `wren-2` when taken; `fallback` for a name without letters.
pub fn new_id(name: &str, fallback: &str, taken: impl Fn(&str) -> bool) -> String {
    let mut slug = String::new();
    for c in name.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
        if slug.len() >= 40 {
            break;
        }
    }
    let slug = slug.trim_matches('-');
    let base = if slug.is_empty() { fallback } else { slug };
    if !taken(base) {
        return base.to_owned();
    }
    (2..10_000u32).map(|n| format!("{base}-{n}")).find(|id| !taken(id)).unwrap_or_else(|| format!("{base}-{}", name.len()))
}

/// The colors a companion may pick (the Spaces' own, and a few more).
pub const COLORS: [&str; 10] = ["#3b82f6", "#16a34a", "#d97706", "#9333ea", "#e11d48", "#0891b2", "#64748b", "#c2410c", "#4d7c0f", "#db2777"];

/// The calm tones a companion that didn't pick a color gets, by its name: no red, orange,
/// amber or pink, which read as a warning or an error beside its status.
pub const NAME_COLORS: [&str; 6] = ["#3b82f6", "#16a34a", "#9333ea", "#0891b2", "#64748b", "#4d7c0f"];

/// A color for a companion that didn't pick one: one of [`NAME_COLORS`], by its name (case
/// and spaces around it aside).
pub fn derived_color(name: &str) -> String {
    let h = name.trim().to_lowercase().bytes().fold(5381u32, |h, b| h.wrapping_mul(33) ^ u32::from(b));
    let i = usize::try_from(h).unwrap_or(0) % NAME_COLORS.len();
    NAME_COLORS.get(i).copied().unwrap_or("#64748b").to_owned()
}

/// `s` on one line (runs of white space as one space), cut at a word to at most `max`
/// characters with an ellipsis.
pub fn one_line(s: &str, max: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= max {
        return s;
    }
    let cut: String = s.chars().take(max.saturating_sub(1)).collect();
    let at_word = match cut.rfind(' ') {
        Some(i) if i > cut.len() / 2 => cut.get(..i).unwrap_or(&cut),
        _ => cut.as_str(),
    };
    format!("{}…", at_word.trim_end_matches([' ', ',', ';', ':', '-']))
}

/// The first sentence of `about`, said about the companion rather than to it, if it can be:
/// "Wren keeps my reading list." is "Keeps my reading list."; "You help with the user's
/// garden." is "Helps with your garden."; "You are a …" and other instructions aren't.
fn about_line(about: &str, name: &str) -> Option<String> {
    let first = about.lines().map(str::trim).find(|l| !l.is_empty())?;
    let first = first.split_whitespace().collect::<Vec<_>>().join(" ");
    let first = first.as_str();
    // The first sentence: up to a full stop, question or exclamation mark followed by a space.
    let end = first.char_indices().find(|&(i, c)| matches!(c, '.' | '!' | '?') && first.get(i + 1..).is_some_and(|r| r.is_empty() || r.starts_with(' ')));
    let sentence = end.and_then(|(i, _)| first.get(..=i)).unwrap_or(first).trim();
    let (lead, rest) = sentence.split_once(' ')?;
    let lead_bare = lead.trim_end_matches([',', ':']);
    let said = if lead_bare.eq_ignore_ascii_case("you") {
        // "You help with …": its verb, said of it.
        let (verb, rest) = rest.split_once(' ').unwrap_or((rest, ""));
        let verb = third_person(verb)?;
        format!("{verb} {rest}")
    } else if !name.trim().is_empty() && lead_bare.eq_ignore_ascii_case(name.trim()) && rest.starts_with(|c: char| c.is_lowercase()) {
        rest.to_owned()
    } else if matches!(
        lead_bare.to_ascii_lowercase().as_str(),
        "your" | "you're" | "you'll" | "you've" | "you'd" | "as" | "act" | "be" | "always" | "never" | "do" | "don't" | "please"
    ) {
        return None;
    } else {
        sentence.to_owned()
    };
    let said = to_you(&said);
    let mut chars = said.trim().chars();
    let first = chars.next()?;
    Some(first.to_uppercase().chain(chars).collect())
}

/// Words a model wrote about "the user", said to the user: "the user's plan" is "your plan",
/// "the user" is "you".
/// Only the whole words: "the users" and "the username" stay as they are.
pub fn to_you(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    let mut before: Option<char> = None;
    while !rest.is_empty() {
        let lead = rest.get(..8).filter(|w| w.eq_ignore_ascii_case("the user"));
        let starts_word = before.is_none_or(|c| !c.is_alphanumeric());
        if let (Some(w), true) = (lead, starts_word) {
            let after = rest.get(8..).unwrap_or_default();
            let capital = w.starts_with('T');
            let (said, used) = match after.strip_prefix("'s").or_else(|| after.strip_prefix("\u{2019}s")) {
                Some(tail) if !tail.starts_with(char::is_alphanumeric) => (if capital { "Your" } else { "your" }, after.len() - tail.len()),
                _ if !after.starts_with(char::is_alphanumeric) => (if capital { "You" } else { "you" }, 0),
                _ => ("", usize::MAX),
            };
            if used != usize::MAX {
                out.push_str(said);
                rest = after.get(used..).unwrap_or_default();
                before = said.chars().last();
                continue;
            }
        }
        let Some(c) = rest.chars().next() else { break };
        out.push(c);
        before = Some(c);
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    out
}

/// "help" said of someone else: "helps" ("watch": "watches", "carry": "carries"); `None` for
/// what isn't an action ("are", "will", "should", …).
fn third_person(verb: &str) -> Option<String> {
    let v = verb.to_lowercase();
    if v.is_empty() || !v.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    if matches!(v.as_str(), "are" | "were" | "will" | "would" | "should" | "must" | "can" | "could" | "may" | "might" | "shall" | "need" | "do" | "don't") {
        return None;
    }
    let said = if v == "have" {
        "has".to_owned()
    } else if v.ends_with('s') || v.ends_with("sh") || v.ends_with("ch") || v.ends_with('x') || v.ends_with('z') || v.ends_with('o') {
        format!("{v}es")
    } else if let Some(stem) = v.strip_suffix('y').filter(|s| !s.ends_with(['a', 'e', 'i', 'o', 'u'])) {
        format!("{stem}ies")
    } else {
        format!("{v}s")
    };
    let mut c = said.chars();
    Some(c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default())
}

fn color_ok(c: &str) -> bool {
    c.len() == 7 && c.starts_with('#') && c.bytes().skip(1).all(|b| b.is_ascii_hexdigit())
}

/// About how many graphemes `s` is: a character joined to the one before it (a combining
/// mark, a variation selector, a skin tone, a zero-width joiner and what follows it, the
/// second of a flag's pair) doesn't start a new one.
pub fn graphemes(s: &str) -> usize {
    let mut n = 0usize;
    let mut join_next = false;
    let mut regional_open = false;
    for c in s.chars() {
        let u = u32::from(c);
        let extends = matches!(u, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F);
        let regional = (0x1F1E6..=0x1F1FF).contains(&u);
        if u == 0x200D {
            join_next = true;
            continue;
        }
        if join_next || extends || (regional && regional_open) {
            join_next = false;
            regional_open = false;
            continue;
        }
        regional_open = regional;
        n += 1;
    }
    n
}

fn long(s: &str, max: usize) -> bool {
    s.chars().count() > max
}

fn trim_opt(o: &mut Option<String>) {
    if let Some(v) = o {
        *v = v.trim().to_owned();
    }
    if o.as_deref().is_some_and(str::is_empty) {
        *o = None;
    }
}

/// A list of short names: trimmed, blanks and repeats dropped.
fn clean_list(list: &mut Vec<String>) {
    for v in list.iter_mut() {
        *v = v.trim().to_owned();
    }
    list.retain(|v| !v.is_empty());
    let mut seen = std::collections::BTreeSet::new();
    list.retain(|v| seen.insert(v.clone()));
}

impl Companion {
    /// Check an untrusted companion: trims text, caps every field, makes goal ids, and
    /// refuses what doesn't fit. The id may be empty (a new companion: the engine makes one);
    /// otherwise it must be [`id_ok`]. An unattended "Never ask" becomes "Work freely": on
    /// its own a companion always asks before what only a person may allow. Whether its name
    /// is free is [`Companion::check_unique`].
    pub fn validated(mut self) -> Result<Self, String> {
        self.id = self.id.trim().to_owned();
        self.name = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        self.about = self.about.trim().to_owned();
        self.tagline = one_line(&self.tagline, MAX_TAGLINE_CHARS);
        if !self.id.is_empty() && !id_ok(&self.id) {
            return Err(format!("{:?} isn't a companion id", self.id.chars().take(80).collect::<String>()));
        }
        if self.name.is_empty() {
            return Err(format!("a {} needs a name", words::ONE));
        }
        if long(&self.name, MAX_NAME_CHARS) {
            return Err(format!("{} names are limited to {MAX_NAME_CHARS} characters", words::ONE));
        }
        if self.about.len() > MAX_ABOUT_BYTES {
            return Err(format!("what a {} is for is limited to {} KB", words::ONE, MAX_ABOUT_BYTES / 1024));
        }
        self.look = self.look.validated()?;
        if self.goals.len() > MAX_GOALS {
            return Err(format!("a {} has at most {MAX_GOALS} goals", words::ONE));
        }
        for g in &mut self.goals {
            g.id = g.id.trim().to_owned();
            g.text = g.text.trim().to_owned();
            g.progress = g.progress.trim().to_owned();
            if g.text.is_empty() {
                return Err("a goal can't be empty".into());
            }
            if long(&g.text, MAX_GOAL_CHARS) {
                return Err(format!("goals are limited to {MAX_GOAL_CHARS} characters"));
            }
            if long(&g.progress, MAX_PROGRESS_CHARS) {
                g.progress = g.progress.chars().take(MAX_PROGRESS_CHARS).collect();
            }
            if !g.id.is_empty() && !id_ok(&g.id) {
                return Err(format!("{:?} isn't a goal id", g.id.chars().take(80).collect::<String>()));
            }
        }
        // Goal ids: kept when given and unique, made otherwise (g1, g2, …).
        let mut seen = std::collections::BTreeSet::new();
        for i in 0..self.goals.len() {
            let keep = self.goals.get(i).is_some_and(|g| !g.id.is_empty() && !seen.contains(&g.id));
            if !keep {
                let fresh = (1..=1000usize).map(|n| format!("g{n}")).find(|id| !seen.contains(id) && !self.goals.iter().any(|g| g.id == *id));
                if let (Some(g), Some(id)) = (self.goals.get_mut(i), fresh) {
                    g.id = id;
                }
            }
            if let Some(g) = self.goals.get(i) {
                seen.insert(g.id.clone());
            }
        }
        for o in [&mut self.project, &mut self.home, &mut self.model] {
            trim_opt(o);
            if o.as_deref().is_some_and(|v| long(v, 200)) {
                return Err("bad project, chat or model id".into());
            }
        }
        if self.unattended == Approvals::Yolo {
            self.unattended = Approvals::AllowAll;
        }
        clean_list(&mut self.grants);
        self.grants.sort();
        if self.grants.len() > MAX_GRANTS || self.grants.iter().any(|g| long(g, 200)) {
            return Err(format!("a {} has at most {MAX_GRANTS} tool grants", words::ONE));
        }
        clean_list(&mut self.channels);
        if self.channels.len() > MAX_CHANNELS || self.channels.iter().any(|c| long(c, 200)) {
            return Err(format!("a {} has at most {MAX_CHANNELS} ways to reach you", words::ONE));
        }
        if let Some(q) = &mut self.quiet {
            q.from = q.from.trim().to_owned();
            q.to = q.to.trim().to_owned();
            trim_opt(&mut q.zone);
            if hh_mm(&q.from).is_none() || hh_mm(&q.to).is_none() {
                return Err("quiet hours are two times like 22:00 and 07:00".into());
            }
            if q.zone.as_deref().is_some_and(|z| long(z, 64)) {
                return Err("bad time zone".into());
            }
        }
        self.budget.wakes_per_day = self.budget.wakes_per_day.clamp(1, MAX_WAKES_PER_DAY);
        self.budget.run_minutes = self.budget.run_minutes.clamp(MIN_RUN_MINUTES, MAX_RUN_MINUTES);
        self.budget.work_runs = self.budget.work_runs.clamp(1, MAX_WORK_RUNS);
        self.budget.work_tokens = self.budget.work_tokens.clamp(MIN_WORK_TOKENS, MAX_WORK_TOKENS);
        let extra = serde_json::to_string(&self.extra).map_or(usize::MAX, |s| s.len());
        if extra > 16 * 1024 {
            return Err(format!("a {}'s other settings are too large", words::ONE));
        }
        Ok(self)
    }

    /// Refuse a name another companion (not this one) has, case-insensitively.
    pub fn check_unique(&self, others: &[Companion]) -> Result<(), String> {
        let name = self.name.to_lowercase();
        match others.iter().find(|o| o.id != self.id && o.name.to_lowercase() == name) {
            Some(o) => Err(format!("there's already a {} called {:?}", words::ONE, o.name)),
            None => Ok(()),
        }
    }

    /// Its color: its own, or one made from its name.
    pub fn color(&self) -> String {
        if self.look.color.is_empty() { derived_color(&self.name) } else { self.look.color.clone() }
    }

    /// What it's for in one short line, as the user reads it under its name: its tagline,
    /// else the first sentence of `about` said about it ("You help with the user's garden"
    /// reads "Helps with your garden"), else its first active goal; empty when there's none.
    pub fn line(&self) -> String {
        let tagline = one_line(&self.tagline, MAX_TAGLINE_CHARS);
        if !tagline.is_empty() {
            return tagline;
        }
        if let Some(said) = about_line(&self.about, &self.name) {
            return one_line(&said, MAX_TAGLINE_CHARS);
        }
        self.active_goals().next().map(|g| one_line(&g.text, MAX_TAGLINE_CHARS)).unwrap_or_default()
    }

    /// It reaches the user on `channel`.
    pub fn reaches(&self, channel: &str) -> bool {
        self.channels.iter().any(|c| c == channel)
    }

    /// Its goals still being worked on.
    pub fn active_goals(&self) -> impl Iterator<Item = &Goal> {
        self.goals.iter().filter(|g| g.status == GoalStatus::Active)
    }
}

impl Look {
    fn validated(mut self) -> Result<Self, String> {
        self.icon = self.icon.trim().to_ascii_lowercase();
        if self.icon.is_empty() {
            self.icon = default_icon();
        }
        if self.icon.len() > 64 || !self.icon.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_') {
            return Err(format!("{:?} isn't an icon name", self.icon.chars().take(64).collect::<String>()));
        }
        self.color = self.color.trim().to_ascii_lowercase();
        if !self.color.is_empty() && !color_ok(&self.color) {
            return Err("a color is #rrggbb".into());
        }
        self.glyph = self.glyph.trim().to_owned();
        if graphemes(&self.glyph) > MAX_GLYPH_GRAPHEMES || self.glyph.len() > 32 {
            return Err("a glyph is at most two letters or one emoji".into());
        }
        Ok(self)
    }
}

impl Room {
    /// Check an untrusted room: a name, at most [`MAX_ROOM_MEMBERS`] members that are all in
    /// `known_companions`, and a lead among them (none: the first member).
    pub fn validated(mut self, known_companions: &[&str]) -> Result<Self, String> {
        self.id = self.id.trim().to_owned();
        self.name = self.name.split_whitespace().collect::<Vec<_>>().join(" ");
        if !self.id.is_empty() && !id_ok(&self.id) {
            return Err(format!("{:?} isn't a {} id", self.id.chars().take(80).collect::<String>(), words::ROOM));
        }
        if self.name.is_empty() {
            return Err(format!("a {} needs a name", words::ROOM));
        }
        if long(&self.name, MAX_NAME_CHARS) {
            return Err(format!("{} names are limited to {MAX_NAME_CHARS} characters", words::ROOM));
        }
        clean_list(&mut self.members);
        if self.members.len() > MAX_ROOM_MEMBERS {
            return Err(format!("a {} has at most {MAX_ROOM_MEMBERS} {}", words::ROOM, words::MANY));
        }
        if let Some(m) = self.members.iter().find(|m| !known_companions.contains(&m.as_str())) {
            return Err(format!("there's no {} {:?}", words::ONE, m.chars().take(64).collect::<String>()));
        }
        trim_opt(&mut self.lead);
        trim_opt(&mut self.chat);
        if self.lead.as_ref().is_some_and(|l| !self.members.contains(l)) {
            return Err(format!("the lead of a {} is one of its {}", words::ROOM, words::MANY));
        }
        if self.lead.is_none() {
            self.lead = self.members.first().cloned();
        }
        if self.chat.as_deref().is_some_and(|c| long(c, 200)) {
            return Err("bad chat id".into());
        }
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wren() -> Companion {
        Companion {
            name: "  Wren ".into(),
            about: "Keeps an eye on the garden club mail.".into(),
            goals: vec![Goal { text: "Watch the club mail".into(), ..Goal::default() }, Goal { text: " Reading list ".into(), ..Goal::default() }],
            ..Companion::default()
        }
    }

    #[test]
    fn validates_caps_and_makes_goal_ids() {
        let c = wren().validated().unwrap();
        assert_eq!(c.name, "Wren");
        assert_eq!(c.goals.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), ["g1", "g2"]);
        assert_eq!(c.goals[1].text, "Reading list");
        assert_eq!(c.unattended, Approvals::ReadOnly, "on its own it only reads unless told otherwise");
        assert_eq!(c.channels, [CHANNEL_DESKTOP]);
        assert_eq!(c.quiet, Some(Quiet::default()));
        assert!(c.awake);
        // every field is capped
        assert!(Companion { name: String::new(), ..wren() }.validated().is_err());
        assert!(Companion { name: "x".repeat(MAX_NAME_CHARS + 1), ..wren() }.validated().is_err());
        assert!(Companion { about: "x".repeat(MAX_ABOUT_BYTES + 1), ..wren() }.validated().is_err());
        assert!(Companion { goals: vec![Goal { text: "g".into(), ..Goal::default() }; MAX_GOALS + 1], ..wren() }.validated().is_err());
        assert!(Companion { goals: vec![Goal { text: "g".repeat(MAX_GOAL_CHARS + 1), ..Goal::default() }], ..wren() }.validated().is_err());
        assert!(Companion { goals: vec![Goal::default()], ..wren() }.validated().is_err(), "an empty goal");
        assert!(Companion { grants: (0..=MAX_GRANTS).map(|i| format!("t{i}")).collect(), ..wren() }.validated().is_err());
        assert!(Companion { channels: (0..=MAX_CHANNELS).map(|i| format!("c{i}")).collect(), ..wren() }.validated().is_err());
        assert!(Companion { id: "../etc".into(), ..wren() }.validated().is_err());
        assert!(Companion { look: Look { color: "red".into(), ..Look::default() }, ..wren() }.validated().is_err());
        assert!(Companion { look: Look { icon: "../x".into(), ..Look::default() }, ..wren() }.validated().is_err());
        assert!(Companion { look: Look { glyph: "ABC".into(), ..Look::default() }, ..wren() }.validated().is_err());
        assert!(Companion { quiet: Some(Quiet { from: "25:00".into(), ..Quiet::default() }), ..wren() }.validated().is_err());
        let long_progress = Companion { goals: vec![Goal { text: "g".into(), progress: "p".repeat(5000), ..Goal::default() }], ..wren() };
        assert_eq!(long_progress.validated().unwrap().goals[0].progress.chars().count(), MAX_PROGRESS_CHARS);
        let b = Companion { budget: Budget { wakes_per_day: 1000, run_minutes: 0, work_runs: 0, work_tokens: u64::MAX }, ..wren() }.validated().unwrap().budget;
        assert_eq!((b.wakes_per_day, b.run_minutes, b.work_runs, b.work_tokens), (MAX_WAKES_PER_DAY, MIN_RUN_MINUTES, 1, MAX_WORK_TOKENS));
        assert_eq!((c.pace, c.learn_chats), (None, true), "always working where it's free, learning from your chats");
        // repeated goal ids get fresh ones
        let twice = Companion {
            goals: vec![Goal { id: "g2".into(), text: "a".into(), ..Goal::default() }, Goal { id: "g2".into(), text: "b".into(), ..Goal::default() }],
            ..wren()
        };
        assert_eq!(twice.validated().unwrap().goals.iter().map(|g| g.id.as_str()).collect::<Vec<_>>(), ["g2", "g1"]);
    }

    #[test]
    fn unattended_never_ask_becomes_work_freely() {
        let c = Companion { unattended: Approvals::Yolo, attended: Some(Approvals::Yolo), ..wren() }.validated().unwrap();
        assert_eq!(c.unattended, Approvals::AllowAll);
        assert_eq!(c.attended, Some(Approvals::Yolo), "when you talk to it, your chat's choice stands");
    }

    #[test]
    fn names_are_unique_case_insensitively() {
        let a = Companion { id: "wren".into(), ..wren() }.validated().unwrap();
        let b = Companion { id: "other".into(), name: "WREN".into(), ..wren() }.validated().unwrap();
        assert!(b.check_unique(std::slice::from_ref(&a)).is_err());
        assert!(a.check_unique(std::slice::from_ref(&a)).is_ok(), "its own name is fine");
        let c = Companion { id: "c".into(), name: "Robin".into(), ..wren() };
        assert!(c.check_unique(&[a, b]).is_ok());
        assert_eq!(new_id("Wren!", "companion", |_| false), "wren");
        assert_eq!(new_id("Wren", "companion", |id| id == "wren"), "wren-2");
        assert_eq!(new_id("🐦", "companion", |_| false), "companion");
    }

    #[test]
    fn unknown_fields_survive_a_round_trip() {
        let text = r#"{"name":"Wren","look":{"icon":"bird","shape":"star","halo":true},"mood":"sunny","goals":[{"text":"x","status":"someday"}]}"#;
        let c: Companion = serde_json::from_str(text).unwrap();
        assert_eq!(c.extra.get("mood"), Some(&Value::String("sunny".into())));
        assert_eq!(c.look.shape, Shape::Other);
        assert_eq!(c.goals[0].status, GoalStatus::Other);
        let back: Value = serde_json::to_value(c.clone().validated().unwrap()).unwrap();
        assert_eq!(back["mood"], "sunny");
        let again: Companion = serde_json::from_value(back).unwrap();
        assert_eq!(again.extra, c.extra);
        // the least a hand edit can say
        let c: Companion = serde_json::from_str(r#"{"name":"A"}"#).unwrap();
        assert_eq!((c.unattended, c.awake, c.budget, c.look.icon.as_str()), (Approvals::ReadOnly, true, Budget::default(), DEFAULT_ICON));
    }

    #[test]
    fn the_default_pace_follows_the_endpoint() {
        assert_eq!(Pace::effective(None, true), Pace::Always);
        assert_eq!(Pace::effective(None, false), Pace::Few);
        assert_eq!(Pace::effective(Some(Pace::CheckIns), true), Pace::CheckIns);
        assert_eq!(Pace::effective(Some(Pace::Always), false), Pace::Always, "you may choose it on a paid one");
        let c: Companion = serde_json::from_str(r#"{"name":"A","pace":"sometimes","budget":{"wakes_per_day":3}}"#).unwrap();
        assert_eq!((c.pace, c.budget.work_runs, c.budget.work_tokens), (Some(Pace::Other), DEFAULT_WORK_RUNS, DEFAULT_WORK_TOKENS));
        assert_eq!(Pace::effective(c.pace, true), Pace::CheckIns, "a pace a newer byob wrote works the least");
    }

    #[test]
    fn glyphs_count_graphemes() {
        assert_eq!(graphemes("WR"), 2);
        assert_eq!(graphemes("👍🏽"), 1, "a skin tone joins its emoji");
        assert_eq!(graphemes("👩‍🌾"), 1, "a zero-width joiner joins");
        assert_eq!(graphemes("🇩🇪"), 1, "a flag is a pair");
        assert_eq!(graphemes("é"), 1);
        assert_eq!(graphemes("❤️"), 1);
        assert!(Companion { look: Look { glyph: "👩‍🌾".into(), ..Look::default() }, ..wren() }.validated().is_ok());
    }

    #[test]
    fn quiet_hours_wrap_past_midnight() {
        let q = Quiet::default();
        assert!(q.covers(23 * 60) && q.covers(0) && q.covers(6 * 60 + 59));
        assert!(!q.covers(7 * 60) && !q.covers(12 * 60) && !q.covers(21 * 60 + 59));
        let day = Quiet { from: "12:00".into(), to: "13:00".into(), zone: None };
        assert!(day.covers(12 * 60 + 30) && !day.covers(13 * 60));
        assert_eq!(hh_mm("8:05"), Some(485));
        assert_eq!(hh_mm("24:00"), None);
    }

    #[test]
    fn rooms_have_known_members_and_a_lead() {
        let r = Room { name: " Garden ".into(), members: vec!["wren".into(), "robin".into(), "wren".into()], ..Room::default() };
        let ok = r.clone().validated(&["wren", "robin"]).unwrap();
        assert_eq!((ok.name.as_str(), ok.members.len(), ok.lead.as_deref()), ("Garden", 2, Some("wren")));
        assert!(r.clone().validated(&["wren"]).is_err(), "robin isn't a companion");
        assert!(Room { lead: Some("finch".into()), ..r.clone() }.validated(&["wren", "robin", "finch"]).is_err());
        let many = Room { members: (0..=MAX_ROOM_MEMBERS).map(|i| format!("c{i}")).collect(), ..r };
        let known: Vec<String> = (0..=MAX_ROOM_MEMBERS).map(|i| format!("c{i}")).collect();
        assert!(many.validated(&known.iter().map(String::as_str).collect::<Vec<_>>()).is_err());
    }

    /// Regression: the line under its name was the first line of its persona, which models
    /// write as instructions ("You help with the user's home projects…").
    #[test]
    fn its_line_is_a_short_description_not_its_instructions() {
        let c = |about: &str, tagline: &str| Companion { name: "Juniper".into(), about: about.into(), tagline: tagline.into(), ..Companion::default() };
        let long = "You help with the user's home projects and fitness. You keep an eye out for good 8x10 garden shed kits.";
        assert_eq!(c(long, "").line(), "Helps with your home projects and fitness.");
        assert_eq!(c(long, "Shed kits and my knee").line(), "Shed kits and my knee", "its tagline first");
        assert_eq!(c("Juniper keeps my reading list and suggests what to read next.", "").line(), "Keeps my reading list and suggests what to read next.");
        assert_eq!(c("Keeps an eye on the garden club mail.", "").line(), "Keeps an eye on the garden club mail.");
        assert_eq!(c("You watch the club mail", "").line(), "Watches the club mail");
        assert_eq!(c("You carry my lists.", "").line(), "Carries my lists.");
        // Instructions it can't say of it: its first goal, else nothing.
        let mut odd = c("You are a friendly helper. Be brief.", "");
        assert_eq!(odd.line(), "");
        odd.goals = vec![Goal { text: "Find two good shed kits under $1,500".into(), ..Goal::default() }];
        assert_eq!(odd.line(), "Find two good shed kits under $1,500");
        assert_eq!(c("Your job: watch the mail.", "").line(), "");
        // A goal a model wrote about "the user" reads as said to you on its page.
        assert_eq!(to_you("Keep the user's running plan on track for the user"), "Keep your running plan on track for you");
        // Only the whole words: other users and a username stay as they were.
        assert_eq!(to_you("Tell the users; the username; The user\u{2019}s plan. Ask the user."), "Tell the users; the username; Your plan. Ask you.");
        assert_eq!(c("You'll watch the mail.", "").line(), "");
        assert_eq!(c("You  watch\tthe club mail.", "").line(), "Watches the club mail.");
        // One short line, however it's written.
        let t =
            Companion { name: "A".into(), tagline: format!("  Keeps\nan eye {}", "on everything ".repeat(20)), ..Companion::default() }.validated().unwrap();
        assert!(t.tagline.chars().count() <= MAX_TAGLINE_CHARS && !t.tagline.contains('\n') && t.tagline.ends_with('…'), "{:?}", t.tagline);
        assert!(t.tagline.starts_with("Keeps an eye on"));
    }

    /// Regression: Juniper got red from its name, so "Resting" looked like an error.
    #[test]
    fn colors_from_names_are_never_warning_colors() {
        for name in ["Juniper", "Wren", "Ada", "Robin", "Finch", "Sage", "Ivy", "Otto", "Pip", "Moss", "Hazel", "Fern"] {
            let c = derived_color(name);
            assert!(NAME_COLORS.contains(&c.as_str()), "{name}: {c}");
            assert!(!["#e11d48", "#c2410c", "#d97706", "#db2777"].contains(&c.as_str()), "{name}: {c}");
        }
        assert!(NAME_COLORS.iter().all(|c| COLORS.contains(c)), "each one the New flow offers too");
        assert_eq!(derived_color(" wren "), derived_color("Wren"));
    }

    #[test]
    fn colors_derive_from_names() {
        let c = wren().validated().unwrap();
        assert!(color_ok(&c.color()));
        assert_eq!(c.color(), derived_color("Wren"));
        let own = Companion { look: Look { color: "#AABBCC".into(), ..Look::default() }, ..wren() }.validated().unwrap();
        assert_eq!(own.color(), "#aabbcc");
    }
}
