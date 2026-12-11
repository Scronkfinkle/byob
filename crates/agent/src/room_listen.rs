//! Listening to a seitan room: one thread per room a chat is in, long-polling the relay (it
//! holds each poll up to 50 s, so an idle room costs one request a minute or so). What other
//! participants post goes to the engine ([`crate::Input::RoomMessages`]); the chat stays idle
//! meanwhile. The thread ends when its flag is set (the room was left or closed, the chat
//! deleted or ended), when the room is gone at the relay, or when the engine is gone. Errors
//! back off from 2 s to a minute; an answer that comes back at once with nothing (a relay that
//! doesn't hold polls) waits a second before the next, so there is no busy loop.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use byob_seitan::Error;

use crate::Input;
use crate::rooms::Rooms;

/// How long one poll asks the relay to wait.
const POLL_SECS: u64 = 50;
/// The first and longest wait after an error.
const BACKOFF_MIN: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// The shortest time between two polls.
const MIN_GAP: Duration = Duration::from_secs(1);

/// Start listening to room `alias` of `chat` until `stop` is set.
pub(crate) fn spawn(rooms: Arc<Rooms>, chat: String, alias: String, stop: Arc<AtomicBool>) {
    let name = format!("byob-room-{}", alias.chars().take(20).collect::<String>());
    let (c, a, s) = (chat.clone(), alias.clone(), Arc::clone(&stop));
    let r = Arc::clone(&rooms);
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listen(&r, &c, &a, &s))).is_err() {
            log::error!("listening to a seitan room crashed; it stops (leave and join again to listen)");
        }
        r.listener_ended(&c, &a, &s);
        r.changed(&c);
    });
    if let Err(e) = spawned {
        log::warn!("couldn't listen to a seitan room: {e}");
        rooms.listener_ended(&chat, &alias, &stop);
    }
}

/// Sleep `d`, waking early when `stop` is set; `false` if it was.
fn nap(d: Duration, stop: &AtomicBool) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if stop.load(Ordering::Relaxed) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100).min(until.saturating_duration_since(Instant::now())));
    }
    !stop.load(Ordering::Relaxed)
}

fn listen(rooms: &Arc<Rooms>, chat: &str, alias: &str, stop: &AtomicBool) {
    let mut after: i64 = 0;
    let mut backoff = BACKOFF_MIN;
    // Our own sender id when we started: a room left and joined again under the same alias is
    // another listener's.
    let mut sender: Option<String> = None;
    while !stop.load(Ordering::Relaxed) {
        let Ok(m) = rooms.get(chat, Some(alias)) else { return };
        if *sender.get_or_insert_with(|| m.sender_id.clone()) != m.sender_id {
            return;
        }
        // Never before what the model has seen, or before we joined.
        after = after.max(m.cursor).max(m.joined_at_seq);
        let started = Instant::now();
        match m.read(&rooms.relay, after, POLL_SECS, Some(stop)) {
            // Stopped while the answer was on its way (the room was left): it's not ours to hand on.
            Ok(_) if stop.load(Ordering::Relaxed) => return,
            Ok(page) => {
                backoff = BACKOFF_MIN;
                let new: Vec<_> = page.messages.into_iter().filter(|x| x.seq > after).collect();
                let came = !new.is_empty();
                if let Some(last) = new.last() {
                    after = last.seq;
                }
                // Not our own posts (nor anything with our sender id): they start nothing.
                let others: Vec<_> = new.into_iter().filter(|x| !x.mine && !x.spoof).collect();
                if !others.is_empty() && !rooms.send(Input::RoomMessages { chat: chat.to_owned(), alias: alias.to_owned(), messages: others }) {
                    return;
                }
                if page.close_protected != m.close_protected {
                    let mut m = m;
                    m.close_protected = page.close_protected;
                    rooms.update(chat, &m);
                }
                if !came && started.elapsed() < MIN_GAP && !nap(MIN_GAP, stop) {
                    return;
                }
            }
            Err(Error::Stopped) => return,
            Err(e @ (Error::Gone | Error::Closed)) => {
                let why = if e == Error::Closed { "was closed by a participant" } else { "is gone (it expired or was closed)" };
                rooms.remove(chat, alias);
                rooms.send(Input::RoomNotice { chat: chat.to_owned(), text: format!("seitan room {alias} {why}; this chat left it.") });
                return;
            }
            Err(e) => {
                log::info!("seitan room {alias}: {e}; trying again in {}s", backoff.as_secs());
                if !nap(backoff, stop) {
                    return;
                }
                backoff = (backoff * 2).min(BACKOFF_MAX);
            }
        }
    }
}
