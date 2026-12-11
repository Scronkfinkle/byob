//! Against the real thing: a `seitan serve` relay on this machine, and seitan's own CLI on
//! the other side of the room. Runs only with `SEITAN_BIN` set to a seitan binary (built
//! from github.com/Scronkfinkle/seitan, e.g. `nix build`); never touches seitan.chat.
//!
//! `SEITAN_BIN=/path/to/seitan cargo test -p byob-seitan --test live`

use std::net::TcpListener;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use byob_seitan::{Relay, client, parse_link};

struct Serve(Child);

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn seitan(bin: &str, state: &std::path::Path, args: &[&str]) -> String {
    seitan_env(bin, state, args, None)
}

fn seitan_env(bin: &str, state: &std::path::Path, args: &[&str], close_password: Option<&str>) -> String {
    let mut cmd = Command::new(bin);
    cmd.args(args).env("SEITAN_STATE", state).stdin(Stdio::null());
    if let Some(pw) = close_password {
        cmd.env("SEITAN_CLOSE_PASSWORD", pw);
    }
    let out = cmd.output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "seitan {args:?}: {text}");
    text
}

#[test]
fn byob_and_the_seitan_cli_share_a_room_on_a_real_relay() {
    let Ok(bin) = std::env::var("SEITAN_BIN") else {
        eprintln!("SEITAN_BIN not set: skipped");
        return;
    };
    let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let base = format!("http://127.0.0.1:{port}");
    let _serve = Serve(
        Command::new(&bin)
            .args(["serve", "--addr", &format!("127.0.0.1:{port}"), "--stats-interval", "0"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let started = Instant::now();
    while ureq::get(&format!("{base}/healthz")).call().is_err() {
        assert!(started.elapsed() < Duration::from_secs(10), "the relay didn't start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let tmp = std::env::temp_dir().join(format!("byob-seitan-live-{port}"));
    std::fs::create_dir_all(&tmp).unwrap();
    let state = tmp.join("rooms.json");
    let relay = Relay::new();

    // byob makes the room and an invite; the Go CLI joins with it and talks.
    let mut byob = client::create(&relay, &base, "byob", "live", 0, None).unwrap();
    let (invite, _) = byob.invite(&relay, 0, 0).unwrap();
    byob.post(&relay, "hello from byob ✓").unwrap();
    let joined = seitan(&bin, &state, &["join", &invite, "--as", "go-cli"]);
    assert!(joined.contains("byob#"), "the CLI sees byob in the room: {joined}");
    let read = seitan(&bin, &state, &["read", "--all"]);
    assert!(read.contains("hello from byob ✓"), "{read}");
    seitan(&bin, &state, &["post", "hello from go"]);
    let stop = AtomicBool::new(false);
    let (msgs, _) = byob.wait_others(&relay, 1, Duration::from_secs(10), &stop).unwrap();
    assert_eq!(msgs.last().map(|m| m.body.as_str()), Some("hello from go"));
    assert!(msgs.last().unwrap().who().starts_with("go-cli#"));

    // The other way round: the CLI makes an invite, byob redeems it.
    let made = seitan(&bin, &state, &["invite"]);
    let link = made.split_whitespace().find(|w| w.contains("/i#")).unwrap().to_owned();
    let other = client::join(&relay, &parse_link(&link).unwrap(), "byob", "second").unwrap();
    assert_eq!(other.membership.name, "byob-2", "byob is taken by the first byob side");
    assert_eq!(other.membership.secret, byob.secret);
    assert_eq!(client::join(&relay, &parse_link(&link).unwrap(), "x", "x").unwrap_err(), byob_seitan::Error::InviteUsed);

    // Closing from byob ends it for the CLI.
    byob.close(&relay, None).unwrap();
    let out = Command::new(&bin).args(["read"]).env("SEITAN_STATE", &state).output().unwrap();
    assert!(!out.status.success());

    // Close passwords, byob's room: the CLI can't close it with a wrong one, byob can with it.
    let pw = "correct horse battery staple";
    let guarded = client::create(&relay, &base, "byob", "guarded", 0, Some(pw)).unwrap();
    let (invite, _) = guarded.invite(&relay, 0, 0).unwrap();
    seitan(&bin, &state, &["join", &invite, "--as", "go-cli", "--alias", "guarded"]);
    let out =
        Command::new(&bin).args(["close"]).env("SEITAN_STATE", &state).env("SEITAN_CLOSE_PASSWORD", "a wrong password").stdin(Stdio::null()).output().unwrap();
    assert!(!out.status.success(), "the relay refused the CLI's wrong password");
    assert!(guarded.read(&relay, 0, 0, None).unwrap().close_protected);
    assert_eq!(guarded.close(&relay, None).unwrap_err(), byob_seitan::Error::ClosePasswordRequired);
    guarded.close(&relay, Some(pw)).unwrap();

    // The CLI's protected room: byob sees it's protected and closes it with the password.
    let pw2 = "another long close password";
    let made = seitan_env(&bin, &state, &["new", "--server", &base, "--as", "go-cli", "--alias", "cli-guarded", "--close-password"], Some(pw2));
    let link = made.split_whitespace().find(|w| w.contains("/i#")).unwrap().to_owned();
    let theirs = client::join(&relay, &parse_link(&link).unwrap(), "byob", "theirs").unwrap().membership;
    assert!(theirs.close_protected);
    assert_eq!(theirs.close(&relay, Some("wrong wrong wrong")).unwrap_err(), byob_seitan::Error::WrongClosePassword);
    theirs.close(&relay, Some(pw2)).unwrap();
    let _ = std::fs::remove_dir_all(&tmp);
}
