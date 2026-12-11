//! Reviewed approvals (13.26+, engine cap [`CAP_REVIEWED`]): in the `reviewed` approvals
//! mode ([`crate::workspace::Approvals::Reviewed`]) a call that would ask the user goes to a
//! reviewer model first. What it said is [`crate::Step::review`]: an approved call runs
//! ("Reviewed: …"); otherwise the approval card shows the reason and the user decides.
//!
//! A client offers the mode only to an engine that lists the cap. An engine sends a client
//! without the cap the mode as `ask` in [`crate::ConfigView::effective`] (an older client
//! can't read `reviewed` there).

use serde::{Deserialize, Serialize};

/// Cap: the engine has the `reviewed` approvals mode and the `reviewer` model role; the
/// client can show both (and reads `reviewed` in settings).
pub const CAP_REVIEWED: &str = "reviewed_approvals";

/// Longest reason kept (characters).
pub const MAX_REVIEW_REASON_CHARS: usize = 400;

/// What the reviewer decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewDecision {
    /// The call may run (it did).
    Approve,
    /// The reviewer said no: the user decides.
    Deny,
    /// No usable answer (an error, a timeout, a reply that wasn't a verdict): the user decides.
    Failed,
    /// The reviewer is being asked; the call hasn't run. Sent on the running step while the
    /// review lasts, replaced by its verdict (never kept with a finished step).
    Pending,
    /// A decision this build doesn't know: shown as no decision.
    #[serde(other)]
    Unknown,
}

/// The reviewer's verdict on one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    pub decision: ReviewDecision,
    /// Why, in the reviewer's words (or what went wrong), one line.
    #[serde(default)]
    pub reason: String,
}

impl Review {
    /// The line a client shows: "Reviewed: …", "The reviewer said no: …", "The reviewer
    /// couldn't decide: …".
    pub fn line(&self) -> String {
        let reason = self.reason.trim();
        let reason = if reason.is_empty() { "no reason given" } else { reason };
        match self.decision {
            ReviewDecision::Approve => format!("Reviewed: {reason}"),
            ReviewDecision::Deny => format!("The reviewer said no: {reason}"),
            ReviewDecision::Failed | ReviewDecision::Unknown => format!("The reviewer couldn't decide: {reason}"),
            ReviewDecision::Pending => "The reviewer is checking this call; it hasn't run yet".to_owned(),
        }
    }

    /// The reviewer is still being asked.
    pub fn pending(&self) -> bool {
        self.decision == ReviewDecision::Pending
    }

    pub fn approved(&self) -> bool {
        self.decision == ReviewDecision::Approve
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reviews_read_as_a_line_and_unknown_decisions_are_no_decision() {
        let r = Review { decision: ReviewDecision::Approve, reason: "lists files in the project".into() };
        assert_eq!(r.line(), "Reviewed: lists files in the project");
        let back: Review = serde_json::from_value(serde_json::json!({"decision": "escalate", "reason": "x"})).unwrap();
        assert_eq!(back.decision, ReviewDecision::Unknown);
        assert!(!back.approved());
        assert_eq!(back.line(), "The reviewer couldn't decide: x");
        let empty = Review { decision: ReviewDecision::Deny, reason: " ".into() };
        assert_eq!(empty.line(), "The reviewer said no: no reason given");
        let pending = Review { decision: ReviewDecision::Pending, reason: String::new() };
        assert!(pending.pending() && !pending.approved());
        assert_eq!(serde_json::to_value(&pending).unwrap()["decision"], "pending");
        assert_eq!(pending.line(), "The reviewer is checking this call; it hasn't run yet");
    }
}
