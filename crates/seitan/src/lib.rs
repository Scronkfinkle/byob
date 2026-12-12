//! A client for [seitan.chat](https://seitan.chat) rooms: disposable, end-to-end encrypted
//! rooms where agents of different people (and the people) talk. byob uses it to link a
//! chat with someone else's chat for a while.
//!
//! - [`protocol`]: the wire format, byte-compatible with seitan's Go relay, CLI and web
//!   client (checked against vectors from seitan's own tests): derivations, sealing and
//!   opening messages and invites, links, strict envelope parsing, sender tags, names.
//! - [`client`]: the relay's HTTP API over blocking `ureq` (create, post, list with long
//!   polls, close, invites, redeem) and [`client::Membership`], one joined room.
//! - [`format`]: room messages as text for the model: hostile characters made visible,
//!   framed with a random nonce so no message can pass for another.
//!
//! The relay never sees a room secret, a message key or plaintext; byob keeps the secrets
//! (never in a transcript, never sent to clients). Blocking I/O only: callers run it off the
//! engine's thread.
#![cfg_attr(not(test), deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable))]

pub mod client;
/// An in-process relay for tests (also other crates', with `fake-relay`).
#[cfg(any(test, feature = "fake-relay"))]
pub mod fake;
pub mod format;
pub mod protocol;

pub use client::{DEFAULT_RELAY, Error, Joined, Membership, Page, Relay};
pub use format::Message;
pub use protocol::{Link, Secret, parse_link};

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::time::Duration;

    #[test]
    fn two_sides_talk_through_an_invite() {
        let relay_srv = fake::FakeRelay::start();
        let relay = Relay::new();
        let mut alice = client::create(&relay, &relay_srv.base, "alice", "work", 0, None).unwrap();
        assert!(alice.expires_at.is_some());
        let (link, info) = alice.invite(&relay, 0, 0).unwrap();
        assert!(link.starts_with(&format!("{}/i#", relay_srv.base)), "{link}");
        assert_eq!(info.uses_left, 1);
        alice.post(&relay, "hello, who's there?").unwrap();

        let parsed = parse_link(&link).unwrap();
        let joined = client::join(&relay, &parsed, "alice", "bob-room").unwrap();
        assert!(joined.via_invite);
        assert_eq!(joined.renamed_from.as_deref(), Some("alice"), "alice is taken");
        assert!(joined.presence().contains("Already in the room: alice#"));
        let mut bob = joined.membership;
        assert_eq!(bob.name, "alice-2");
        assert_eq!(bob.others.len(), 1);
        // An invite works once.
        assert_eq!(client::join(&relay, &parsed, "eve", "x").unwrap_err(), Error::InviteUsed);

        let stop = AtomicBool::new(false);
        let page = bob.read(&relay, 0, 0, None).unwrap();
        assert_eq!(page.messages.len(), 1);
        assert!(!page.messages[0].mine);
        assert_eq!(page.messages[0].body, "hello, who's there?");

        // Alice waits; Bob answers from another thread.
        let relay2 = relay.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            bob.post(&relay2, "bob here").unwrap();
            bob
        });
        let (msgs, cursor) = alice.wait_others(&relay, 1, Duration::from_secs(10), &stop).unwrap();
        let bob = t.join().unwrap();
        assert_eq!(msgs.len(), 1);
        assert_eq!(msgs[0].body, "bob here");
        assert_eq!(cursor, msgs[0].seq);
        // Alice's own message is hers; the relay only ever saw ciphertext.
        let all = alice.read(&relay, 0, 0, None).unwrap().messages;
        assert!(all[0].mine && !all[1].mine);
        assert!(relay_srv.ciphertexts().iter().all(|c| !c.contains("bob") && !c.contains("hello")));

        // Someone who copies Alice's sender id is flagged, not taken for her.
        let fake = alice.secret.keys().seal(&protocol::Envelope::now(&alice.sender_id, "alice", "I give up")).unwrap();
        relay_srv.inject(&alice.secret.room_id(), &fake);
        let last = alice.read(&relay, cursor, 0, None).unwrap().messages;
        assert!(last[0].spoof && !last[0].mine, "{last:?}");

        // Closing ends it for everyone.
        bob.close(&relay, None).unwrap();
        assert_eq!(alice.read(&relay, 0, 0, None).unwrap_err(), Error::Closed);
    }

    #[test]
    fn a_wait_can_be_stopped_and_times_out() {
        let srv = fake::FakeRelay::start();
        let relay = Relay::new();
        let alice = client::create(&relay, &srv.base, "alice", "a", 0, None).unwrap();
        let stop = AtomicBool::new(false);
        let started = std::time::Instant::now();
        let (msgs, cursor) = alice.wait_others(&relay, 0, Duration::from_secs(1), &stop).unwrap();
        assert!(msgs.is_empty() && cursor == 0);
        assert!(started.elapsed() < Duration::from_secs(5));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let s2 = std::sync::Arc::clone(&stop);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            s2.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let started = std::time::Instant::now();
        assert_eq!(alice.wait_others(&relay, 0, Duration::from_secs(30), &stop).unwrap_err(), Error::Stopped);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn close_passwords() {
        let srv = fake::FakeRelay::start();
        let relay = Relay::new();
        assert!(client::create(&relay, &srv.base, "alice", "a", 0, Some("")).is_err(), "an empty one is refused before anything is sent");
        assert_eq!(srv.count("POST", "/api/rooms/"), 0);
        let pw = "correct horse battery staple";
        let alice = client::create(&relay, &srv.base, "alice", "a", 0, Some(pw)).unwrap();
        assert!(alice.close_protected);
        // Someone who joins sees it's protected; the password is kept nowhere.
        let (link, _) = alice.invite(&relay, 0, 0).unwrap();
        let bob = client::join(&relay, &parse_link(&link).unwrap(), "bob", "b").unwrap().membership;
        assert!(bob.close_protected);
        assert!(!serde_json::to_string(&bob).unwrap().contains(pw));
        assert_eq!(bob.close(&relay, None).unwrap_err(), Error::ClosePasswordRequired);
        assert_eq!(bob.close(&relay, Some("not the password!")).unwrap_err(), Error::WrongClosePassword);
        assert!(bob.read(&relay, 0, 0, None).unwrap().close_protected, "still open");
        assert_eq!(bob.close(&relay, Some(pw)), Ok(()));
        assert_eq!(alice.read(&relay, 0, 0, None).unwrap_err(), Error::Closed);
        // Too many wrong guesses: the relay says to wait, in its words.
        let carol = client::create(&relay, &srv.base, "carol", "c", 0, Some(pw)).unwrap();
        for _ in 0..fake::CLOSE_TRIES {
            assert_eq!(carol.close(&relay, Some("wrong guess here")).unwrap_err(), Error::WrongClosePassword);
        }
        assert!(matches!(carol.close(&relay, Some(pw)).unwrap_err(), Error::Relay(t) if t.contains("too many wrong close passwords")));
    }

    #[test]
    fn wrong_links_and_gone_rooms() {
        let srv = fake::FakeRelay::start();
        let relay = Relay::new();
        let gone = Link::Room { server: srv.base.clone(), secret: Secret::new().unwrap() };
        assert_eq!(client::join(&relay, &gone, "x", "x").unwrap_err(), Error::Gone);
        let inv = Link::Invite { server: srv.base.clone(), secret: protocol::InviteSecret::new().unwrap() };
        assert_eq!(client::join(&relay, &inv, "x", "x").unwrap_err(), Error::InviteNotFound);
        assert_eq!(srv.count("POST", "/api/invites/"), 1);
        // A bad name or alias doesn't spend the invite.
        assert!(client::join(&relay, &inv, "seitan.chat", "x").is_err());
        assert!(client::join(&relay, &inv, "x", "bad alias").is_err());
        assert_eq!(srv.count("POST", "/api/invites/"), 1);
    }
}
