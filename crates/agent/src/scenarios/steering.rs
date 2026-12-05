//! Steering: a message sent while a reply runs reaches the model at the reply's next step,
//! and the transcript (and every later request, after a restart too) shows where it landed.

use std::sync::mpsc::{Sender, channel};

use byob_protocol::{ApprovalAnswer, EntryRole};

use super::*;

impl World {
    /// Send a message without waiting: the reply runs once this returns.
    fn begin(&mut self, text: &str) {
        self.tell(ClientMsg::SendMessage { text: text.into(), attachments: vec![] });
        self.wait(|m| matches!(m, ServerMsg::EntryAdded(e) if e.role == EntryRole::Assistant).then_some(()));
    }

    /// Steer the running reply with `text`; returns once it waits in the queue for the next step.
    fn steer(&mut self, text: &str) {
        self.tell(ClientMsg::Steer { text: text.into(), attachments: vec![] });
        self.wait(|m| match m {
            ServerMsg::Queue(q) => q.items.iter().any(|i| i.steer && i.text == text).then_some(()),
            _ => None,
        });
    }

    /// Wait until `n` replies have finished; their errors.
    fn replies_done(&mut self, n: usize) -> Vec<Option<String>> {
        let mut out = Vec::new();
        while out.len() < n {
            out.push(self.wait(|m| match m {
                ServerMsg::EntryFinished { error, .. } => Some(error.clone()),
                _ => None,
            }));
        }
        self.model.check();
        out
    }

    /// The transcript as (role, text) pairs.
    fn story(&self) -> Vec<(EntryRole, String)> {
        self.seen.entries.iter().map(|e| (e.role, e.content.clone())).collect()
    }
}

/// An answer that waits for the test to say go (so a message can be steered in first).
fn held(answer: Answer) -> (Sender<()>, Script) {
    let (go, wait) = channel::<()>();
    let script: Script = Box::new(move |_| {
        let _ = wait.recv_timeout(PATIENCE);
        answer
    });
    (go, script)
}

fn roles(r: &Request) -> Vec<String> {
    r.messages().iter().map(|m| m["role"].as_str().unwrap_or_default().to_owned()).collect()
}

/// A correction typed while the model works lands at its next step: the request after the
/// tool's result carries it as the newest user message, the reply goes on with it, and the
/// transcript shows the reply up to there, the message, and the rest. Later requests (after
/// a restart too) send the same sequence.
#[test]
fn a_message_sent_mid_reply_reaches_the_model_at_its_next_step() {
    let mut w = World::new();
    w.file("logs/app.log", "old lines\n");
    w.file("README.md", "# Loom\n");
    let (go, first) = held(Answer::call("read_file", json!({"path": "logs/app.log"})).with_text("Reading the logs first."));
    w.model.script.lock().unwrap().push_back(first);
    w.model.answers(|r| {
        // Same turn: the call, its result, then the user's correction, before any more work.
        assert_eq!(roles(r)[1..], ["user", "assistant", "tool", "user"], "{:?}", r.0);
        assert_eq!(r.user_texts(), ["clean up the logs", "no, leave the logs; tidy the README"]);
        assert!(r.last_result().contains("old lines"), "{}", r.last_result());
        Answer::call("read_file", json!({"path": "README.md"})).with_text("Switching to the README.")
    });
    w.model.says("The README is tidy.");
    w.begin("clean up the logs");
    w.steer("no, leave the logs; tidy the README");
    go.send(()).unwrap();
    assert_eq!(w.replies_done(2), [None, None]);
    let story = vec![
        (EntryRole::User, "clean up the logs".to_owned()),
        (EntryRole::Assistant, "Reading the logs first.".to_owned()),
        (EntryRole::User, "no, leave the logs; tidy the README".to_owned()),
        (EntryRole::Assistant, "Switching to the README.\n\nThe README is tidy.".to_owned()),
    ];
    assert_eq!(w.story(), story);
    // Each part keeps its own steps; both parts are finished, the reply's stats on the last.
    let (first, rest) = (&w.seen.entries[1], &w.seen.entries[3]);
    assert_eq!(first.steps.iter().map(|s| s.title.contains("app.log")).collect::<Vec<_>>(), [true]);
    assert_eq!(rest.steps.len(), 1);
    assert!(rest.steps[0].title.contains("README"), "{:?}", rest.steps);
    assert!(first.done && rest.done && first.stats.is_none() && rest.stats.is_some());

    // The next turn's model reads the same sequence, and after a restart too.
    let check = |r: &Request, new: &str| {
        assert_eq!(r.user_texts(), ["clean up the logs", "no, leave the logs; tidy the README", new]);
        replies_say_what_they_did(r);
    };
    w.model.answers(move |r| {
        check(r, "thanks");
        Answer::text("Welcome.")
    });
    assert_eq!(w.send("thanks").text(), "Welcome.");
    w.restart();
    assert_eq!(w.story()[..4], story[..]);
    w.model.answers(move |r| {
        assert_eq!(r.user_texts()[..2], ["clean up the logs", "no, leave the logs; tidy the README"]);
        replies_say_what_they_did(r);
        Answer::text("Still here.")
    });
    assert_eq!(w.send("again").text(), "Still here.");
}

/// The two parts of the steered reply in [`a_message_sent_mid_reply_reaches_the_model_at_its_next_step`]
/// as later requests send them. The part before the steer says what it did: its text alone
/// ("Reading the logs first.") doesn't, and tool calls aren't sent back. Regression: live, a
/// model asked afterwards which files it had read answered "none".
fn replies_say_what_they_did(r: &Request) {
    let said = r.assistant_texts();
    assert!(
        said[0].starts_with(&format!("Reading the logs first.\n\n{}\n- ", crate::compact::TOOLS_USED))
            && said[0].contains("app.log")
            && !said[0].contains("README"),
        "{said:?}"
    );
    assert_eq!(said[1], "Switching to the README.\n\nThe README is tidy.");
}

/// A reply that only used tools before the user steered it (no text) still reads, later, as
/// the tools it used, not as a failed reply.
#[test]
fn a_part_with_only_tools_reads_as_its_tools_later() {
    let mut w = World::new();
    w.file("a.txt", "a\n");
    let (go, first) = held(Answer::call("read_file", json!({"path": "a.txt"})));
    w.model.script.lock().unwrap().push_back(first);
    w.model.says("Done.");
    w.begin("look at a.txt");
    w.steer("and be brief");
    go.send(()).unwrap();
    assert_eq!(w.replies_done(2), [None, None]);
    w.model.answers(|r| {
        let said = r.assistant_texts();
        assert!(said[0].starts_with(&format!("{}\n- ", crate::compact::TOOLS_USED)) && said[0].contains("a.txt"), "{said:?}");
        assert!(!said.iter().any(|s| s.contains("No reply")), "{said:?}");
        Answer::text("OK.")
    });
    w.restart();
    assert_eq!(w.send("next").text(), "OK.");
}

/// Regression: a message steered in with ten images went to the model with all ten, but
/// later turns, rebuilding the history, show only as many as the limit allows, so the
/// request changed at that message (and the server's prompt cache missed from there). It
/// goes with the images later turns will show.
#[test]
fn a_steered_messages_images_go_the_same_on_later_turns() {
    use super::images::{images_in, png};
    let mut w = World::new();
    w.file("a.txt", "a\n");
    let shots: Vec<String> = (0..10).map(|i| w.upload(&format!("s{i}.png"), &png(i))).collect();
    let (go, first) = held(Answer::call("read_file", json!({"path": "a.txt"})));
    w.model.script.lock().unwrap().push_back(first);
    w.model.says("Ten squares.");
    w.begin("look at a.txt");
    w.tell(ClientMsg::Steer { text: "and at these".into(), attachments: shots });
    w.wait(|m| match m {
        ServerMsg::Queue(q) => q.items.iter().any(|i| i.steer).then_some(()),
        _ => None,
    });
    go.send(()).unwrap();
    assert_eq!(w.replies_done(2), [None, None]);
    w.model.says("Still ten.");
    assert_eq!(w.send("how many?").error, None);
    let reqs = w.model.requests();
    let steered = |r: &Request| r.messages().iter().find(|m| content_text(m).starts_with("and at these")).cloned().expect("the steered message");
    assert!(images_in(&reqs[1]) <= crate::turn::MAX_LIVE_IMAGES, "{} images shown", images_in(&reqs[1]));
    assert_eq!(steered(&reqs[1]), steered(&reqs[2]), "the steered message changed on the next turn");
}

/// A message steered in while the model gives its final answer (no next step) isn't lost: it
/// starts the next turn, as a queued one would.
#[test]
fn a_message_sent_when_no_step_comes_starts_the_next_turn() {
    let mut w = World::new();
    let (go, first) = held(Answer::text("Here is the plan."));
    w.model.script.lock().unwrap().push_back(first);
    w.model.answers(|r| {
        assert_eq!(r.user_texts(), ["make a plan", "shorter, please"]);
        assert_eq!(r.assistant_texts(), ["Here is the plan."]);
        Answer::text("Plan: weave.")
    });
    w.begin("make a plan");
    w.steer("shorter, please");
    go.send(()).unwrap();
    assert_eq!(w.replies_done(2), [None, None]);
    assert_eq!(
        w.story(),
        [
            (EntryRole::User, "make a plan".to_owned()),
            (EntryRole::Assistant, "Here is the plan.".to_owned()),
            (EntryRole::User, "shorter, please".to_owned()),
            (EntryRole::Assistant, "Plan: weave.".to_owned()),
        ]
    );
}

/// A reply waiting for an approval gets the message once the call is answered and has run,
/// before its next request.
#[test]
fn a_reply_waiting_for_an_approval_gets_the_message_when_it_goes_on() {
    let mut w = World::with(|c| c.policy = Some(crate::Policy::default()));
    w.model.calls("write_file", json!({"path": "notes.md", "content": "a loom"}));
    w.model.answers(|r| {
        assert_eq!(r.user_texts(), ["note it down", "call it loom.md instead"]);
        Answer::text("Renamed it.")
    });
    w.begin("note it down");
    let card = w.wait(|m| match m {
        ServerMsg::StepUpdated { step, .. } if step.status == StepStatus::Waiting => Some(step.id),
        _ => None,
    });
    w.steer("call it loom.md instead");
    w.tell(ClientMsg::Approve { step: card, answer: ApprovalAnswer::Allow });
    assert_eq!(w.replies_done(2), [None, None]);
    assert_eq!(w.story()[2], (EntryRole::User, "call it loom.md instead".to_owned()));
    assert_eq!(w.read("notes.md").as_deref(), Some("a loom"));
}

/// A stop with a steering message waiting keeps it, paused, as an ordinary queued message;
/// a command is never steered in (it waits for the reply to end).
#[test]
fn a_stop_keeps_the_message_queued_and_commands_wait() {
    let mut w = World::new();
    w.model.calls("run_command", json!({"command": "sleep 30"}));
    w.begin("wait a while");
    w.wait(|m| matches!(m, ServerMsg::StepUpdated { step, .. } if step.status == StepStatus::Running).then_some(()));
    w.steer("never mind");
    w.tell(ClientMsg::Steer { text: "/compact".into(), attachments: vec![] });
    let q = w.wait(|m| match m {
        ServerMsg::Queue(q) if q.items.len() == 2 => Some(q.clone()),
        _ => None,
    });
    assert_eq!(q.items.iter().map(|i| (i.text.as_str(), i.steer)).collect::<Vec<_>>(), [("never mind", true), ("/compact", false)]);
    w.tell(ClientMsg::Cancel);
    let q = w.wait(|m| match m {
        ServerMsg::Queue(q) if q.paused.is_some() => Some(q.clone()),
        _ => None,
    });
    assert_eq!(q.items.iter().map(|i| (i.text.as_str(), i.steer)).collect::<Vec<_>>(), [("never mind", false), ("/compact", false)]);
    assert_eq!(w.seen.entries.iter().filter(|e| e.role == EntryRole::User).count(), 1);
}
