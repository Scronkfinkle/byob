//! An in-process seitan relay for tests (never the real seitan.chat): rooms, messages with
//! long polls, close, invites and redeeming, on a local `TcpListener`, in memory. It checks
//! the access token like the real relay (a wrong one is 404) and sees only ciphertext.
//! Test code: it panics on what it can't do.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::protocol::hash_token;

#[derive(Default)]
struct Room {
    token_hash: String,
    messages: Vec<(i64, String, String)>,
    expires_at: String,
    closed: bool,
    /// The hash of its close token (empty: anyone with the key may close it).
    close_hash: String,
    /// Wrong close passwords so far.
    wrong: u32,
}

struct Invite {
    room: String,
    ciphertext: String,
    uses_left: i64,
    used: i64,
    expires_at: String,
}

#[derive(Default)]
pub struct State {
    rooms: BTreeMap<String, Room>,
    invites: BTreeMap<String, Invite>,
    next_seq: i64,
    /// (method, path without the query) of every request.
    pub requests: Vec<(String, String)>,
}

/// A running fake relay.
pub struct FakeRelay {
    /// `http://127.0.0.1:PORT`
    pub base: String,
    pub state: Arc<(Mutex<State>, Condvar)>,
}

impl FakeRelay {
    pub fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let state: Arc<(Mutex<State>, Condvar)> = Arc::default();
        let st = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let st = Arc::clone(&st);
                std::thread::spawn(move || serve(&st, stream));
            }
        });
        Self { base, state }
    }

    /// How many requests went to `path_prefix` with `method`.
    pub fn count(&self, method: &str, path_prefix: &str) -> usize {
        self.state.0.lock().unwrap().requests.iter().filter(|(m, p)| m == method && p.starts_with(path_prefix)).count()
    }

    /// Every ciphertext the relay holds (to check nothing was sent in the clear).
    pub fn ciphertexts(&self) -> Vec<String> {
        self.state.0.lock().unwrap().rooms.values().flat_map(|r| r.messages.iter().map(|m| m.1.clone())).collect()
    }

    /// Post a raw ciphertext into a room by id, as a hostile participant could.
    pub fn inject(&self, room_id: &str, ciphertext: &str) -> i64 {
        let (lock, cv) = &*self.state;
        let mut s = lock.lock().unwrap();
        s.next_seq += 1;
        let seq = s.next_seq;
        s.rooms.get_mut(room_id).unwrap().messages.push((seq, ciphertext.to_owned(), now(0)));
        cv.notify_all();
        seq
    }
}

fn now(plus_secs: i64) -> String {
    (chrono::Utc::now() + chrono::Duration::seconds(plus_secs)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn serve(state: &Arc<(Mutex<State>, Condvar)>, stream: std::net::TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let (mut len, mut auth, mut close_token) = (0usize, String::new(), String::new());
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth = v.trim().trim_start_matches("Bearer ").to_owned();
            } else if k.eq_ignore_ascii_case(crate::protocol::CLOSE_TOKEN_HEADER) {
                close_token = v.trim().to_owned();
            }
        }
    }
    let mut body = vec![0; len];
    let _ = reader.read_exact(&mut body);
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let q = |k: &str| query.split('&').find_map(|kv| kv.strip_prefix(&format!("{k}="))).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    state.0.lock().unwrap().requests.push((method.clone(), path.to_owned()));
    let segs: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    let (status, answer) = match (method.as_str(), segs.as_slice()) {
        ("POST", ["api", "rooms", id]) => create(state, id, &body),
        ("POST", ["api", "rooms", id, "messages"]) => post(state, id, &auth, &body),
        ("GET", ["api", "rooms", id, "messages"]) => list(state, id, &auth, q("after"), q("wait")),
        ("DELETE", ["api", "rooms", id]) => close(state, id, &auth, &close_token),
        ("POST", ["api", "rooms", id, "invites"]) => invite(state, id, &auth, &body),
        ("POST", ["api", "invites", id, "redeem"]) => redeem(state, id),
        _ => (404, json!({"error": "not found"})),
    };
    let text = answer.to_string();
    let mut stream = stream;
    let _ = write!(stream, "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
}

type Reply = (u16, Value);

/// The room, if the token fits (else 404, as the real relay answers).
fn room<'a>(s: &'a mut State, id: &str, token: &str) -> Result<&'a mut Room, Reply> {
    match s.rooms.get_mut(id) {
        Some(r) if r.token_hash == hash_token(token) && r.closed => Err((410, json!({"error": "room was closed by a participant"}))),
        Some(r) if r.token_hash == hash_token(token) => Ok(r),
        _ => Err((404, json!({"error": "room not found"}))),
    }
}

fn create(state: &Arc<(Mutex<State>, Condvar)>, id: &str, body: &Value) -> Reply {
    let mut s = state.0.lock().unwrap();
    if s.rooms.contains_key(id) {
        return (409, json!({"error": "room exists"}));
    }
    let ttl = body["ttl_seconds"].as_i64().filter(|t| *t > 0).unwrap_or(3600);
    let expires_at = now(ttl);
    let token_hash = body["token_hash"].as_str().unwrap_or_default().to_owned();
    let close_hash = body["close_hash"].as_str().unwrap_or_default().to_owned();
    s.rooms.insert(id.to_owned(), Room { token_hash, close_hash, expires_at: expires_at.clone(), ..Room::default() });
    (201, json!({"id": id, "expires_at": expires_at}))
}

fn post(state: &Arc<(Mutex<State>, Condvar)>, id: &str, token: &str, body: &Value) -> Reply {
    let (lock, cv) = &**state;
    let mut s = lock.lock().unwrap();
    s.next_seq += 1;
    let seq = s.next_seq;
    let ct = body["ciphertext"].as_str().unwrap_or_default().to_owned();
    match room(&mut s, id, token) {
        Ok(r) => r.messages.push((seq, ct, now(0))),
        Err(e) => return e,
    }
    cv.notify_all();
    (200, json!({"seq": seq}))
}

fn list(state: &Arc<(Mutex<State>, Condvar)>, id: &str, token: &str, after: i64, wait: i64) -> Reply {
    let (lock, cv) = &**state;
    let deadline = Instant::now() + Duration::from_secs(wait.clamp(0, 60) as u64);
    let mut s = lock.lock().unwrap();
    loop {
        let r = match room(&mut s, id, token) {
            Ok(r) => r,
            Err(e) => return e,
        };
        let msgs: Vec<Value> =
            r.messages.iter().filter(|m| m.0 > after).map(|(seq, ct, at)| json!({"seq": seq, "ciphertext": ct, "received_at": at})).collect();
        let now_t = Instant::now();
        if !msgs.is_empty() || now_t >= deadline {
            return (200, json!({"messages": msgs, "expires_at": r.expires_at, "closed": false, "close_protected": !r.close_hash.is_empty()}));
        }
        s = cv.wait_timeout(s, deadline - now_t).unwrap().0;
    }
}

/// Wrong close passwords before the room refuses more tries (the real relay: 10 in 10 minutes).
pub const CLOSE_TRIES: u32 = 3;

fn close(state: &Arc<(Mutex<State>, Condvar)>, id: &str, token: &str, close_token: &str) -> Reply {
    let (lock, cv) = &**state;
    let mut s = lock.lock().unwrap();
    match room(&mut s, id, token) {
        Ok(r) if r.wrong >= CLOSE_TRIES => return (429, json!({"error": "too many wrong close passwords from your network; try again later"})),
        Ok(r) if !r.close_hash.is_empty() && close_token.is_empty() => return (403, json!({"error": "this room has a close password"})),
        Ok(r) if !r.close_hash.is_empty() && hash_token(close_token) != r.close_hash => {
            r.wrong += 1;
            return (403, json!({"error": "wrong close password"}));
        }
        Ok(r) => r.closed = true,
        Err(e) => return e,
    }
    s.invites.retain(|_, i| i.room != id);
    cv.notify_all();
    (200, json!({}))
}

fn invite(state: &Arc<(Mutex<State>, Condvar)>, id: &str, token: &str, body: &Value) -> Reply {
    let mut s = state.0.lock().unwrap();
    if let Err(e) = room(&mut s, id, token) {
        return e;
    }
    let uses = body["uses"].as_i64().filter(|u| *u > 0).unwrap_or(1);
    let ttl = body["ttl_seconds"].as_i64().filter(|t| *t > 0).unwrap_or(900);
    let invite_id = body["invite_id"].as_str().unwrap_or_default().to_owned();
    let expires_at = now(ttl);
    s.invites.insert(
        invite_id.clone(),
        Invite {
            room: id.to_owned(),
            ciphertext: body["ciphertext"].as_str().unwrap_or_default().to_owned(),
            uses_left: uses,
            used: 0,
            expires_at: expires_at.clone(),
        },
    );
    (201, json!({"invite_id": invite_id, "uses_left": uses, "used": 0, "expires_at": expires_at}))
}

fn redeem(state: &Arc<(Mutex<State>, Condvar)>, id: &str) -> Reply {
    let mut s = state.0.lock().unwrap();
    match s.invites.get_mut(id) {
        Some(i) if i.uses_left <= 0 => (410, json!({"error": "invite was already used"})),
        Some(i) => {
            i.uses_left -= 1;
            i.used += 1;
            let _ = &i.expires_at;
            (200, json!({"ciphertext": i.ciphertext}))
        }
        None => (404, json!({"error": "invite not found"})),
    }
}
