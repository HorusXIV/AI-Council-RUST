//! Python module: `orchestrator/states.py`.
//!
//! The task state machine. No other module may decide which transitions are legal.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use crate::models::TaskState as S;

pub const TERMINAL: &[S] = &[S::Completed, S::Failed, S::Cancelled];
pub const LEASED: &[S] = &[S::Running, S::Validating];

const STOP: &[S] = &[S::Cancelled, S::Failed];

pub static TRANSITIONS: LazyLock<HashMap<S, HashSet<S>>> = LazyLock::new(|| {
    let set = |items: &[S]| -> HashSet<S> { items.iter().copied().collect() };
    let with_stop = |items: &[S]| -> HashSet<S> {
        items.iter().chain(STOP.iter()).copied().collect()
    };
    HashMap::from([
        (
            S::Pending,
            with_stop(&[S::Ready, S::WaitingDependency, S::NeedsApproval]),
        ),
        (S::WaitingDependency, with_stop(&[S::Ready])),
        (
            S::Ready,
            with_stop(&[
                S::Running,
                S::WaitingQuota,
                S::NeedsHelp,
                S::NeedsApproval,
            ]),
        ),
        (
            S::Running,
            with_stop(&[
                S::Ready,
                S::WaitingMessage,
                S::WaitingDependency,
                S::WaitingQuota,
                S::NeedsHelp,
                S::Validating,
                S::NeedsApproval,
            ]),
        ),
        (S::WaitingMessage, with_stop(&[S::Ready, S::NeedsHelp])),
        (S::WaitingQuota, with_stop(&[S::Ready, S::NeedsHelp])),
        (S::NeedsHelp, with_stop(&[S::Ready, S::NeedsApproval])),
        (
            S::Validating,
            with_stop(&[
                S::Ready,
                S::Reviewing,
                S::Completed,
                S::NeedsHelp,
                S::NeedsApproval,
            ]),
        ),
        (
            S::Reviewing,
            with_stop(&[
                S::Ready,
                S::Completed,
                S::WaitingQuota,
                S::NeedsHelp,
                S::NeedsApproval,
            ]),
        ),
        (
            S::NeedsApproval,
            with_stop(&[S::Ready, S::Completed, S::NeedsHelp]),
        ),
        (S::Completed, set(&[])),
        (S::Failed, set(&[])),
        (S::Cancelled, set(&[])),
    ])
});

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct IllegalTransition(pub String);

pub fn check(old: S, new: S) -> Result<(), IllegalTransition> {
    if !TRANSITIONS
        .get(&old)
        .is_some_and(|allowed| allowed.contains(&new))
    {
        return Err(IllegalTransition(format!("{old} -> {new}")));
    }
    Ok(())
}
