//! The permission gate: which tool calls run on their own, which ask the user, and which
//! are refused outright. "Always allow" grants live in the store (per chat or global).

use byob_protocol::ToolAccess;

/// What to do with calls of one [`ToolAccess`] level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule {
    /// Run without asking.
    Allow,
    /// Show an approval card and wait for an answer.
    Ask,
    /// Never run; the model is told why.
    Deny,
}

/// Rule per access level. Default: reads run on their own, everything else asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Policy {
    pub read: Rule,
    pub write: Rule,
    pub network: Rule,
    pub execute: Rule,
    /// YOLO: also run calls a person is normally asked to confirm.
    pub yolo: bool,
    /// Reviewed: a call that would ask (an approval card, a must-confirm one included)
    /// goes to the reviewer model first; the card shows only if it doesn't approve (see
    /// [`crate::review`]). Questions a tool asks while running aren't reviewed.
    pub reviewed: bool,
}

impl Default for Policy {
    fn default() -> Self {
        Self { read: Rule::Allow, write: Rule::Ask, network: Rule::Ask, execute: Rule::Ask, yolo: false, reviewed: false }
    }
}

impl Policy {
    /// Every call runs without asking (`--auto-approve`); must-confirm calls still ask.
    pub const ALLOW_ALL: Self = Self { read: Rule::Allow, write: Rule::Allow, network: Rule::Allow, execute: Rule::Allow, yolo: false, reviewed: false };
    /// Nothing asks, not even must-confirm calls (`--yolo`, the YOLO approvals setting).
    pub const YOLO: Self = Self { yolo: true, ..Self::ALLOW_ALL };
    /// Reads and edits run; network calls, commands and must-confirm calls go to the
    /// reviewer model, and to the user if it doesn't approve (`--reviewed`, the Reviewed
    /// approvals setting).
    pub const REVIEWED: Self = Self { read: Rule::Allow, write: Rule::Allow, network: Rule::Ask, execute: Rule::Ask, yolo: false, reviewed: true };

    /// The rules an approvals setting stands for.
    pub fn for_approvals(a: byob_types::config::Approvals) -> Self {
        use byob_types::config::Approvals;
        match a {
            Approvals::Ask => Self::default(),
            Approvals::AllowEdits => Self { write: Rule::Allow, ..Self::default() },
            Approvals::AllowAll => Self::ALLOW_ALL,
            Approvals::Yolo => Self::YOLO,
            Approvals::Reviewed => Self::REVIEWED,
            Approvals::ReadOnly => Self { read: Rule::Allow, write: Rule::Deny, network: Rule::Deny, execute: Rule::Deny, ..Self::default() },
        }
    }

    pub fn rule(&self, access: ToolAccess) -> Rule {
        match access {
            ToolAccess::Read => self.read,
            ToolAccess::Write => self.write,
            ToolAccess::Network => self.network,
            ToolAccess::Execute => self.execute,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Gate {
    Allow,
    Ask,
    Deny(String),
}

/// Decide one call. `granted` means the user chose "always allow" for this tool (in this
/// chat or everywhere): it skips the question but never overrides a [`Rule::Deny`].
pub fn decide(policy: &Policy, granted: bool, access: ToolAccess) -> Gate {
    match policy.rule(access) {
        Rule::Allow => Gate::Allow,
        Rule::Deny => Gate::Deny(format!("{} tools are turned off", access.label())),
        Rule::Ask if granted => Gate::Allow,
        Rule::Ask => Gate::Ask,
    }
}

/// Decide a card that may be special (`ask`: `None` for an ordinary call, else whether
/// only a person may allow it, see `Step::ask`). A question a tool asks while running is
/// never answered by a grant (the tool remembers the answer itself); a must-confirm call
/// is always asked, whatever the policy (`--auto-approve` included) — unless its level
/// is turned off, or the policy is YOLO.
pub fn decide_ask(policy: &Policy, granted: bool, access: ToolAccess, ask: Option<bool>) -> Gate {
    match ask {
        None => decide(policy, granted, access),
        Some(false) => decide(policy, false, access),
        Some(true) => match policy.rule(access) {
            Rule::Deny => Gate::Deny(format!("{} tools are turned off", access.label())),
            Rule::Allow if policy.yolo => Gate::Allow,
            Rule::Allow | Rule::Ask => Gate::Ask,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_skip_grants_and_must_confirm_calls_always_ask() {
        let all = Policy { read: Rule::Allow, write: Rule::Allow, network: Rule::Allow, execute: Rule::Allow, yolo: false, reviewed: false };
        // --auto-approve answers ordinary questions, never must-confirm ones.
        assert_eq!(decide_ask(&all, false, ToolAccess::Execute, Some(false)), Gate::Allow);
        assert_eq!(decide_ask(&all, true, ToolAccess::Execute, Some(true)), Gate::Ask);
        // A grant doesn't answer a question.
        let p = Policy::default();
        assert_eq!(decide_ask(&p, true, ToolAccess::Execute, Some(false)), Gate::Ask);
        assert_eq!(decide_ask(&p, true, ToolAccess::Execute, None), Gate::Allow);
        assert_eq!(decide_ask(&p, true, ToolAccess::Execute, Some(true)), Gate::Ask);
        let off = Policy { execute: Rule::Deny, ..Policy::default() };
        assert!(matches!(decide_ask(&off, true, ToolAccess::Execute, Some(true)), Gate::Deny(_)));
    }

    /// YOLO: nothing asks, must-confirm calls included; read only still refuses.
    #[test]
    fn yolo_never_asks() {
        let y = Policy::for_approvals(byob_types::config::Approvals::Yolo);
        assert_eq!(y, Policy::YOLO);
        for access in [ToolAccess::Read, ToolAccess::Write, ToolAccess::Network, ToolAccess::Execute] {
            for ask in [None, Some(false), Some(true)] {
                assert_eq!(decide_ask(&y, false, access, ask), Gate::Allow, "{access:?} {ask:?}");
            }
        }
        let ro = Policy::for_approvals(byob_types::config::Approvals::ReadOnly);
        assert!(!ro.yolo && matches!(decide_ask(&ro, false, ToolAccess::Write, Some(true)), Gate::Deny(_)));
    }

    #[test]
    fn default_policy_allows_reads_and_asks_for_the_rest() {
        let p = Policy::default();
        assert_eq!(decide(&p, false, ToolAccess::Read), Gate::Allow);
        for a in [ToolAccess::Write, ToolAccess::Network, ToolAccess::Execute] {
            assert_eq!(decide(&p, false, a), Gate::Ask);
        }
    }

    #[test]
    fn always_skips_asking_but_not_deny() {
        let p = Policy { write: Rule::Ask, execute: Rule::Deny, ..Policy::default() };
        assert_eq!(decide(&p, true, ToolAccess::Write), Gate::Allow);
        assert_eq!(decide(&p, false, ToolAccess::Write), Gate::Ask);
        assert!(matches!(decide(&p, true, ToolAccess::Execute), Gate::Deny(_)));
    }
}
