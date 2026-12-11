//! Talking to a seitan relay over blocking HTTP (ureq), doing all encryption here. The
//! relay is untrusted: answers are size-capped, its error texts sanitized and cut, paging
//! must make progress, and every message is authenticated on its own.
//!
//! Endpoints (seitan's `internal/server/http.go`): `POST /api/rooms/{id}` (create),
//! `POST|GET /api/rooms/{id}/messages` (post, list with `after` and a long-poll `wait`),
//! `DELETE /api/rooms/{id}` (close), `POST /api/rooms/{id}/invites`, `POST
//! /api/invites/{id}/redeem`. Room calls carry `Authorization: Bearer <access token>`.

use std::fmt;
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::format::{self, Message};
use crate::protocol::{self, Envelope, InviteSecret, Keys, Link, Secret, hash_token, reserved_name, sender_tag};

/// The public relay.
pub const DEFAULT_RELAY: &str = "https://seitan.chat";
/// Largest relay answer read (a page is at most about 1 MiB plus one message).
pub const MAX_RESPONSE: u64 = 4 << 20;
/// Pages one read goes through at most (200 messages each).
pub const MAX_PAGES: usize = 25;
/// The relay holds a long poll for at most 60 s; we ask for less.
pub const MAX_POLL_SECS: u64 = 50;
/// Posted seqs remembered per room (older ones become a floor).
pub const MAX_POSTED: usize = 1000;

/// Why a relay call didn't work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// 404: the room expired, was closed, or the link is wrong.
    Gone,
    /// 410: a participant closed the room.
    Closed,
    /// The invite was already redeemed (maybe not by the intended person).
    InviteUsed,
    /// The invite expired, its room closed, or the link is wrong.
    InviteNotFound,
    /// Closing this room needs its close password.
    ClosePasswordRequired,
    /// The close password given is wrong.
    WrongClosePassword,
    /// The relay refused, in its own (sanitized, cut) words.
    Relay(String),
    /// No answer, or one that broke off.
    Network(String),
    /// Something on our side: a bad argument, a message that can't be sent.
    Invalid(String),
    /// The caller stopped waiting.
    Stopped,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Gone => f.write_str("room not found: it expired, was closed, or the link is wrong"),
            Self::Closed => f.write_str("room was closed by a participant"),
            Self::InviteUsed => f.write_str("invite was already used (if you didn't redeem it yourself, someone else did); ask for a new invite"),
            Self::InviteNotFound => f.write_str("invite not found: expired or wrong link; ask for a new invite"),
            Self::ClosePasswordRequired => f.write_str("this room has a close password"),
            Self::WrongClosePassword => f.write_str("wrong close password"),
            Self::Relay(s) => write!(f, "relay: {s}"),
            Self::Network(s) | Self::Invalid(s) => f.write_str(s),
            Self::Stopped => f.write_str("stopped"),
        }
    }
}

impl From<protocol::Invalid> for Error {
    fn from(e: protocol::Invalid) -> Self {
        Self::Invalid(e.0)
    }
}

/// A relay's answer to creating a room.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RoomInfo {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub never_expires: bool,
}

/// An invite's status.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct InviteInfo {
    #[serde(default)]
    pub invite_id: String,
    #[serde(default)]
    pub uses_left: i64,
    #[serde(default)]
    pub used: i64,
    #[serde(default)]
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct Stored {
    seq: i64,
    ciphertext: String,
    #[serde(default)]
    received_at: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ListResponse {
    #[serde(default)]
    messages: Vec<Stored>,
    #[serde(default)]
    expires_at: Option<String>,
    #[serde(default)]
    never_expires: bool,
    #[serde(default)]
    closed: bool,
    #[serde(default)]
    close_protected: bool,
    #[serde(default)]
    more: bool,
}

/// Go writes its zero time for "never"; that and anything unreadable is `None`.
fn expiry(at: Option<String>, never: bool) -> Option<String> {
    at.filter(|a| !never && !a.starts_with("0001-") && protocol::check_time(a).is_ok())
}

/// A blocking HTTP client for relays.
#[derive(Clone)]
pub struct Relay {
    agent: ureq::Agent,
    poll: ureq::Agent,
}

impl Default for Relay {
    fn default() -> Self {
        Self::new()
    }
}

fn agent(timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .timeout_global(Some(timeout))
        .timeout_connect(Some(Duration::from_secs(10)))
        .user_agent(concat!("byob/", env!("CARGO_PKG_VERSION"), " (seitan)"))
        .build()
        .new_agent()
}

/// A ureq error in words (never with the URL: nothing secret is in one, but keep it short).
fn describe(e: &ureq::Error) -> Error {
    Error::Network(match e {
        ureq::Error::Timeout(_) => "the relay took too long to answer".into(),
        ureq::Error::HostNotFound => "the relay wasn't found (no internet connection?)".into(),
        ureq::Error::ConnectionFailed => "couldn't connect to the relay (no internet connection?)".into(),
        ureq::Error::Io(io) => format!("couldn't reach the relay ({:?})", io.kind()),
        _ => "couldn't talk to the relay".into(),
    })
}

type Answer = (u16, Vec<u8>);

fn read(res: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Answer, Error> {
    let mut res = res.map_err(|e| describe(&e))?;
    let status = res.status().as_u16();
    let mut body = Vec::new();
    res.body_mut().as_reader().take(MAX_RESPONSE + 1).read_to_end(&mut body).map_err(|_| Error::Network("the relay's answer broke off".into()))?;
    if body.len() as u64 > MAX_RESPONSE {
        return Err(Error::Network(format!("the relay's answer is larger than {} MiB", MAX_RESPONSE >> 20)));
    }
    Ok((status, body))
}

/// The relay's `{"error": …}`, sanitized, or the status.
fn refusal(status: u16, body: &[u8]) -> Error {
    let text = serde_json::from_slice::<Value>(body).ok().and_then(|v| v.get("error").and_then(Value::as_str).map(format::relay_text));
    Error::Relay(text.filter(|t| !t.is_empty()).unwrap_or_else(|| format!("HTTP {status}")))
}

/// A room call's answer: 404 gone, 410 closed, other errors in the relay's words.
fn room_answer<T: for<'de> Deserialize<'de>>((status, body): Answer) -> Result<T, Error> {
    match status {
        404 => Err(Error::Gone),
        410 => Err(Error::Closed),
        403 => Err(match refusal(403, &body) {
            Error::Relay(t) if t == "this room has a close password" => Error::ClosePasswordRequired,
            Error::Relay(t) if t == "wrong close password" => Error::WrongClosePassword,
            other => other,
        }),
        s if s >= 300 => Err(refusal(s, &body)),
        _ => serde_json::from_slice(if body.is_empty() { b"null" } else { &body }).map_err(|_| Error::Network("the relay's answer can't be read".into())),
    }
}

impl Relay {
    pub fn new() -> Self {
        Self { agent: agent(Duration::from_secs(20)), poll: agent(Duration::from_secs(MAX_POLL_SECS + 15)) }
    }

    fn room_url(server: &str, keys: &Keys, path: &str) -> String {
        format!("{}/api/rooms/{}{path}", server.trim_end_matches('/'), keys.room_id)
    }

    fn bearer(keys: &Keys) -> String {
        format!("Bearer {}", keys.access_token)
    }

    /// Register a new room; `ttl_secs` 0 is the relay's default (an hour on seitan.chat). With
    /// a close password, only someone who knows it can close the room: the relay gets the hash
    /// of its close token ([`protocol::close_token`]), never the password.
    pub fn create(&self, server: &str, secret: &Secret, ttl_secs: u64, close_password: Option<&str>) -> Result<RoomInfo, Error> {
        let keys = secret.keys();
        let mut body = json!({"token_hash": hash_token(&keys.access_token), "ttl_seconds": ttl_secs});
        if let Some(pw) = close_password {
            protocol::check_close_password(pw)?;
            body["close_hash"] = json!(hash_token(&protocol::close_token(pw, &keys.room_id)));
        }
        let res = self.agent.post(&Self::room_url(server, &keys, "")).header("Authorization", &Self::bearer(&keys)).send_json(&body);
        let mut info: RoomInfo = room_answer(read(res)?)?;
        info.expires_at = expiry(info.expires_at.take(), info.never_expires);
        Ok(info)
    }

    /// Post a sealed message; its seq.
    pub fn post(&self, server: &str, keys: &Keys, ciphertext: &str) -> Result<i64, Error> {
        #[derive(Deserialize)]
        struct Posted {
            seq: i64,
        }
        let res = self
            .agent
            .post(&Self::room_url(server, keys, "/messages"))
            .header("Authorization", &Self::bearer(keys))
            .send_json(json!({"ciphertext": ciphertext}));
        room_answer::<Posted>(read(res)?).map(|p| p.seq)
    }

    /// One page of messages after `after`, waiting up to `wait_secs` for one.
    fn page(&self, server: &str, keys: &Keys, after: i64, wait_secs: u64) -> Result<ListResponse, Error> {
        let url = format!("{}?after={after}&wait={}", Self::room_url(server, keys, "/messages"), wait_secs.min(MAX_POLL_SECS));
        let agent = if wait_secs > 0 { &self.poll } else { &self.agent };
        let res = agent.get(&url).header("Authorization", &Self::bearer(keys)).call();
        room_answer(read(res)?)
    }

    /// Close the room for everyone; a protected room needs its close password (sent as the
    /// close token, never as itself).
    pub fn close(&self, server: &str, keys: &Keys, close_password: Option<&str>) -> Result<(), Error> {
        let mut req = self.agent.delete(&Self::room_url(server, keys, "")).header("Authorization", &Self::bearer(keys));
        if let Some(pw) = close_password.filter(|p| !p.is_empty()) {
            req = req.header(protocol::CLOSE_TOKEN_HEADER, &protocol::close_token(pw, &keys.room_id));
        }
        let res = req.call();
        room_answer::<Value>(read(res)?).map(|_| ())
    }

    /// Register a new invite for the room; its link and status. `ttl_secs` and `uses` 0 are
    /// the relay's defaults (15 minutes, once).
    pub fn create_invite(&self, server: &str, secret: &Secret, ttl_secs: u64, uses: u32) -> Result<(String, InviteInfo), Error> {
        let k = InviteSecret::new()?;
        let payload = k.seal(secret)?;
        let keys = secret.keys();
        let body = json!({"invite_id": k.id(), "ciphertext": payload, "ttl_seconds": ttl_secs, "uses": uses});
        let res = self.agent.post(&Self::room_url(server, &keys, "/invites")).header("Authorization", &Self::bearer(&keys)).send_json(&body);
        let mut info: InviteInfo = room_answer(read(res)?)?;
        info.expires_at = expiry(info.expires_at.take(), false);
        Ok((k.link(server), info))
    }

    /// Spend one use of an invite; the room secret.
    pub fn redeem(&self, server: &str, invite: &InviteSecret) -> Result<Secret, Error> {
        #[derive(Deserialize)]
        struct Redeemed {
            ciphertext: String,
        }
        let url = format!("{}/api/invites/{}/redeem", server.trim_end_matches('/'), invite.id());
        let (status, body) = read(self.agent.post(&url).send_empty())?;
        match status {
            410 => Err(Error::InviteUsed),
            404 => Err(Error::InviteNotFound),
            s if s >= 300 => Err(refusal(s, &body)),
            _ => {
                let r: Redeemed = serde_json::from_slice(&body).map_err(|_| Error::Network("the relay's answer can't be read".into()))?;
                Ok(invite.open(&r.ciphertext)?)
            }
        }
    }
}

/// What a read found.
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub messages: Vec<Message>,
    /// When the room expires (RFC 3339), `None` for never or unknown.
    pub expires_at: Option<String>,
    /// The relay keeps it readable but closed (`--keep-closed`).
    pub closed: bool,
    /// Closing it needs a close password.
    pub close_protected: bool,
}

/// Serialized as the base64url secret (only into byob's own state file).
impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.encode())
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Secret::parse(&s).map_err(serde::de::Error::custom)
    }
}

/// One room this side has joined: where, its key, and how we appear in it. Its `Debug`
/// never shows the key.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Membership {
    /// How the model and the user name it (`[A-Za-z0-9._-]{1,32}`).
    pub alias: String,
    /// The relay's base URL.
    pub server: String,
    pub secret: Secret,
    /// Our display name.
    pub name: String,
    /// Our random sender id (in every message we post).
    pub sender_id: String,
    /// The last seq the model has seen.
    #[serde(default)]
    pub cursor: i64,
    /// Seqs we posted (the newest [`MAX_POSTED`]); a message with our sender id at another
    /// seq is someone posing as us.
    #[serde(default)]
    pub posted: Vec<i64>,
    /// The highest seq dropped from `posted`.
    #[serde(default)]
    pub posted_floor: i64,
    /// When the room expires (RFC 3339), if known.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// The other participants seen so far (`name#tag`).
    #[serde(default)]
    pub others: Vec<String>,
    /// Joined with a permanent link (the key may be in a transcript).
    #[serde(default)]
    pub via_room_link: bool,
    /// Closing it needs a close password (never stored: whoever closes it types it).
    #[serde(default)]
    pub close_protected: bool,
    /// The newest seq there was when we joined: what came before is history (`read` shows
    /// it), not news for a listener.
    #[serde(default)]
    pub joined_at_seq: i64,
}

impl fmt::Debug for Membership {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Membership")
            .field("alias", &self.alias)
            .field("server", &self.server)
            .field("name", &self.name)
            .field("cursor", &self.cursor)
            .finish_non_exhaustive()
    }
}

/// A local alias: 1–32 letters, digits, `.`, `_` or `-`.
pub fn alias_ok(a: &str) -> bool {
    (1..=32).contains(&a.len()) && a.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// An alias made from a display name (`Claude Code` → `claude-code`), or `room`.
pub fn alias_from(name: &str) -> String {
    let mut a: String =
        name.trim().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c.to_ascii_lowercase() } else { '-' }).collect();
    a = a.trim_matches('-').chars().take(24).collect();
    if a.is_empty() { "room".into() } else { a }
}

/// A display name we can post under: trimmed, one line, at most 64 characters, not the
/// relay's notice name.
pub fn clean_name(name: &str) -> Result<String, Error> {
    let n: String = format::one_line(name.trim()).chars().take(64).collect();
    if n.is_empty() {
        return Err(Error::Invalid("the display name is empty".into()));
    }
    if reserved_name(&n) {
        return Err(Error::Invalid(format!("the name {:?} is reserved for relay notices; pick another name", protocol::RELAY_NOTICE_FROM)));
    }
    Ok(n)
}

/// What [`join`] did.
#[derive(Debug, Clone)]
pub struct Joined {
    pub membership: Membership,
    pub via_invite: bool,
    /// The name asked for, when another participant already used it.
    pub renamed_from: Option<String>,
    /// Messages already in the room.
    pub history: usize,
}

impl Joined {
    /// "You appear as …", "Already in the room: …".
    pub fn presence(&self) -> String {
        format::presence(&self.membership.who(), self.renamed_from.as_deref(), &self.membership.name, &self.membership.others)
    }
}

/// Join from a link: redeem an invite (spending one use) or take a room link, read the
/// history to see who is there, and pick `name-2`, `name-3`, … if `name` is taken.
pub fn join(relay: &Relay, link: &Link, name: &str, alias: &str) -> Result<Joined, Error> {
    let name = clean_name(name)?;
    if !alias_ok(alias) {
        return Err(Error::Invalid(format!("alias {alias:?}: use 1-32 letters, digits, ., _ or -")));
    }
    let (server, secret, via_invite) = match link {
        Link::Invite { server, secret } => (server.clone(), relay.redeem(server, secret)?, true),
        Link::Room { server, secret } => (server.clone(), *secret, false),
    };
    let mut m = Membership {
        alias: alias.to_owned(),
        server,
        secret,
        name: name.clone(),
        sender_id: protocol::new_sender_id()?,
        cursor: 0,
        posted: Vec::new(),
        posted_floor: 0,
        expires_at: None,
        others: Vec::new(),
        via_room_link: !via_invite,
        close_protected: false,
        joined_at_seq: 0,
    };
    let page = m.read(relay, 0, 0, None)?;
    m.joined_at_seq = page.messages.last().map_or(0, |x| x.seq);
    m.name = format::free_name(&name, &page.messages);
    m.expires_at = page.expires_at;
    m.others = format::participants(&page.messages);
    m.close_protected = page.close_protected;
    let renamed_from = (m.name != name).then_some(name);
    // The model starts with what was said before it came (room_read with full history).
    Ok(Joined { membership: m, via_invite, renamed_from, history: page.messages.len() })
}

/// Make a new room on `server` and join it as `name`; with `close_password`, only someone
/// who knows it can close the room.
pub fn create(relay: &Relay, server: &str, name: &str, alias: &str, ttl_secs: u64, close_password: Option<&str>) -> Result<Membership, Error> {
    let server = protocol::check_relay(server)?;
    let name = clean_name(name)?;
    let secret = Secret::new()?;
    let info = relay.create(&server, &secret, ttl_secs, close_password)?;
    Ok(Membership {
        alias: alias.to_owned(),
        server,
        secret,
        name,
        sender_id: protocol::new_sender_id()?,
        cursor: 0,
        posted: Vec::new(),
        posted_floor: 0,
        expires_at: info.expires_at,
        others: Vec::new(),
        via_room_link: false,
        close_protected: close_password.is_some(),
        joined_at_seq: 0,
    })
}

impl Membership {
    pub fn keys(&self) -> Keys {
        self.secret.keys()
    }

    /// How we appear: `name#tag`.
    pub fn who(&self) -> String {
        format::who(&self.name, &sender_tag(&self.sender_id))
    }

    /// The relay's host, for people (`seitan.chat`, `127.0.0.1:8080`).
    pub fn host(&self) -> String {
        self.server.split_once("://").map_or(self.server.as_str(), |(_, h)| h).to_owned()
    }

    fn is_posted(&self, seq: i64) -> bool {
        self.posted.contains(&seq) || (self.posted_floor > 0 && seq <= self.posted_floor)
    }

    fn record_posted(&mut self, seq: i64) {
        self.posted.push(seq);
        if self.posted.len() > MAX_POSTED {
            let over = self.posted.len() - MAX_POSTED;
            let dropped: Vec<i64> = self.posted.drain(..over).collect();
            self.posted_floor = dropped.into_iter().fold(self.posted_floor, i64::max);
        }
    }

    /// Post `body` as us; its seq.
    pub fn post(&mut self, relay: &Relay, body: &str) -> Result<i64, Error> {
        if reserved_name(&self.name) {
            return Err(Error::Invalid("the name is reserved for relay notices".into()));
        }
        let ct = self.keys().seal(&Envelope::now(&self.sender_id, &self.name, body))?;
        let seq = relay.post(&self.server, &self.keys(), &ct)?;
        self.record_posted(seq);
        Ok(seq)
    }

    /// Open stored messages: ours only if we posted that seq, else a spoof.
    fn decrypt(&self, keys: &Keys, stored: Vec<Stored>) -> Vec<Message> {
        stored
            .into_iter()
            .map(|s| match keys.open(&s.ciphertext) {
                Ok(env) => {
                    let ours = env.sid == self.sender_id && !self.sender_id.is_empty();
                    let mine = ours && self.is_posted(s.seq);
                    Message { seq: s.seq, tag: sender_tag(&env.sid), from: env.from, body: env.body, at: env.at, mine, spoof: ours && !mine, error: None }
                }
                Err(e) => Message { seq: s.seq, at: s.received_at, error: Some(e.0), ..Default::default() },
            })
            .collect()
    }

    /// Every message after `after`, long-polling up to `wait_secs` for the first; pages
    /// through the relay's capped answers. `stop` gives up waiting.
    pub fn read(&self, relay: &Relay, after: i64, wait_secs: u64, stop: Option<&AtomicBool>) -> Result<Page, Error> {
        let keys = self.keys();
        let first = match stop {
            Some(stop) if wait_secs > 0 => poll_stoppable(relay, &self.server, &keys, after, wait_secs, stop)?,
            _ => relay.page(&self.server, &keys, after, wait_secs)?,
        };
        let (expires_at, closed, close_protected) = (expiry(first.expires_at.clone(), first.never_expires), first.closed, first.close_protected);
        let mut all = Vec::new();
        let mut last = after;
        let mut res = first;
        for _ in 0..MAX_PAGES {
            // A hostile relay could send the same page forever or go backwards: every seq must
            // be newer than the last.
            for s in std::mem::take(&mut res.messages) {
                if s.seq <= last {
                    return Err(Error::Network("the relay sent messages out of order".into()));
                }
                last = s.seq;
                all.push(s);
            }
            if !res.more || last == after {
                break;
            }
            res = relay.page(&self.server, &keys, last, 0)?;
        }
        Ok(Page { messages: self.decrypt(&keys, all), expires_at, closed, close_protected })
    }

    /// Wait until someone else posts after `after` (or `timeout` passes): every message
    /// seen (ours too) and the new cursor.
    pub fn wait_others(&self, relay: &Relay, after: i64, timeout: Duration, stop: &AtomicBool) -> Result<(Vec<Message>, i64), Error> {
        let deadline = Instant::now() + timeout;
        let mut seen = Vec::new();
        let mut after = after;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let wait = remaining.as_secs().min(MAX_POLL_SECS);
            let page = self.read(relay, after, wait, Some(stop))?;
            let mut others = false;
            for m in page.messages {
                after = m.seq;
                others |= !m.mine;
                seen.push(m);
            }
            if others || remaining <= Duration::from_secs(1) {
                return Ok((seen, after));
            }
            if stop.load(Ordering::Relaxed) {
                return Err(Error::Stopped);
            }
        }
    }

    /// A new invite to this room (see [`Relay::create_invite`]).
    pub fn invite(&self, relay: &Relay, ttl_secs: u64, uses: u32) -> Result<(String, InviteInfo), Error> {
        relay.create_invite(&self.server, &self.secret, ttl_secs, uses)
    }

    /// Close the room for everyone (`close_password` for a protected room).
    pub fn close(&self, relay: &Relay, close_password: Option<&str>) -> Result<(), Error> {
        relay.close(&self.server, &self.keys(), close_password)
    }
}

/// A long poll on a thread of its own, so `stop` ends the wait at once (the request finishes
/// in the background and is dropped).
fn poll_stoppable(relay: &Relay, server: &str, keys: &Keys, after: i64, wait_secs: u64, stop: &AtomicBool) -> Result<ListResponse, Error> {
    let (tx, rx) = mpsc::channel();
    let (relay, server, keys) = (relay.clone(), server.to_owned(), keys.clone());
    std::thread::Builder::new()
        .name("byob-seitan-poll".into())
        .spawn(move || {
            let _ = tx.send(relay.page(&server, &keys, after, wait_secs));
        })
        .map_err(|e| Error::Network(format!("couldn't start waiting: {e}")))?;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(Error::Stopped);
        }
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(r) => return r,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Error::Network("waiting for the relay broke off".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aliases_and_names() {
        assert_eq!(alias_from("Claude Code"), "claude-code");
        assert_eq!(alias_from("  ?? "), "room");
        assert!(alias_ok("a.b_c-1") && !alias_ok("") && !alias_ok("a b") && !alias_ok(&"a".repeat(33)));
        assert_eq!(clean_name(" byob\u{202e} ").unwrap(), "byob\\u202e");
        assert!(clean_name("Seitan.Chat").is_err());
        assert!(clean_name("  ").is_err());
    }

    #[test]
    fn posted_seqs_are_capped_with_a_floor() {
        let mut m = Membership {
            alias: "a".into(),
            server: "https://x".into(),
            secret: Secret::from_bytes([0; 32]),
            name: "n".into(),
            sender_id: "s".into(),
            cursor: 0,
            posted: Vec::new(),
            posted_floor: 0,
            expires_at: None,
            others: Vec::new(),
            via_room_link: false,
            close_protected: false,
            joined_at_seq: 0,
        };
        for s in 1..=1005 {
            m.record_posted(s);
        }
        assert_eq!(m.posted.len(), MAX_POSTED);
        assert_eq!(m.posted_floor, 5);
        assert!(m.is_posted(3) && m.is_posted(1005) && !m.is_posted(1006));
        let json = serde_json::to_string(&m).unwrap();
        assert_eq!(serde_json::from_str::<Membership>(&json).unwrap(), m);
        assert!(!format!("{m:?}").contains(&m.secret.encode()));
    }
}
