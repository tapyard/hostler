//! A device's standing for the caller's workspace (P8a H1c, plan "Design / Devices"): the join
//! of the device service's `DeviceInfo` and the claims engine's `ResourceState`. It is computed
//! only for `devices.list|show` with a validated `workspace_id` (`service/server.rs`); a
//! `devices.changed` broadcast never carries one.

use crate::contract::claims::{ClaimKind, ResourceState};
use crate::contract::devices::{
    DeviceInfo, StandingClaim, StandingState, StandingWorkspace, WorkspaceStanding,
};

/// Where `info` stands for workspace `mine`.
///
/// - `claims`: every live hostler claim on the device (leases, holds, reservations), in the
///   engine's order; `reserved_by`: the reservation's workspace; `waiting`: the requests that
///   wait for it.
/// - `state`, first match wins:
///   1. `taking_over`: a takeover of the device is in progress;
///   2. `foreign`: another workspace holds or reserves it, or an agent-device session of another
///      (or no registered) workspace runs on it. Sessions are `info.sessions`, the same
///      collection the answer shows (H1c-1), never the claims engine's last-tick copy;
///   3. `mine`: this workspace holds or reserves it, or one of its agent-device sessions runs
///      on it;
///   4. `unknown`: a claim end on it waits for an agent-device read, and agent-device's status
///      cannot be read now (`sessions_unreadable`);
///   5. `checking`: a claim end on it waits for a fresh agent-device read;
///   6. `free`.
pub fn standing(
    info: &DeviceInfo,
    state: Option<&ResourceState>,
    mine: &str,
    sessions_unreadable: bool,
) -> WorkspaceStanding {
    let (claims, waiting, seizing) = match state {
        Some(s) => (&s.claims[..], s.waiting.len(), s.seizing),
        None => (&[][..], 0, false),
    };
    let sessions = &info.sessions;
    let listed = claims
        .iter()
        .map(|c| StandingClaim {
            claim_id: c.id.clone(),
            kind: c.kind,
            workspace_id: c.workspace.id.clone(),
            workspace_path: c.workspace.path.clone(),
            holder_pid: c.holder.as_ref().map(|h| h.pid),
            since_ms: c.granted_at_ms,
        })
        .collect();
    let reserved_by = claims
        .iter()
        .find(|c| c.kind == ClaimKind::Reservation)
        .map(|c| StandingWorkspace {
            workspace_id: c.workspace.id.clone(),
            workspace_path: c.workspace.path.clone(),
        });
    let others = claims.iter().any(|c| c.workspace.id != mine)
        || sessions
            .iter()
            .any(|s| s.workspace_id.as_deref() != Some(mine));
    let ours = claims.iter().any(|c| c.workspace.id == mine)
        || sessions
            .iter()
            .any(|s| s.workspace_id.as_deref() == Some(mine));
    let state = if seizing {
        StandingState::TakingOver
    } else if others {
        StandingState::Foreign
    } else if ours {
        StandingState::Mine
    } else if info.checking_sessions && sessions_unreadable {
        StandingState::Unknown
    } else if info.checking_sessions {
        StandingState::Checking
    } else {
        StandingState::Free
    };
    WorkspaceStanding {
        state,
        claims: listed,
        reserved_by,
        waiting: u32::try_from(waiting).unwrap_or(u32::MAX),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contract::claims::{Claim, WaitingRequest, WorkspaceRef, fixtures};
    use crate::contract::devices::AgentDeviceSession;

    fn device() -> DeviceInfo {
        DeviceInfo {
            sessions: Vec::new(),
            checking_sessions: false,
            ..crate::contract::devices::fixtures::info()
        }
    }

    fn claim(id: &str, kind: ClaimKind, workspace: &str) -> Claim {
        Claim {
            id: id.into(),
            kind,
            workspace: WorkspaceRef {
                id: workspace.into(),
                path: format!("/work/{workspace}"),
            },
            ..fixtures::claim()
        }
    }

    fn state(claims: Vec<Claim>) -> ResourceState {
        ResourceState {
            resource: fixtures::screen(),
            claims,
            foreign: Vec::new(),
            waiting: Vec::new(),
            seizing: false,
            seizing_by: None,
        }
    }

    /// The device with one agent-device session of `workspace`.
    fn with_session(workspace: Option<&str>) -> DeviceInfo {
        let mut info = device();
        info.sessions = vec![AgentDeviceSession {
            workspace_id: workspace.map(str::to_owned),
            ..crate::contract::devices::fixtures::info().sessions[0].clone()
        }];
        info
    }

    #[test]
    fn no_claim_is_free_and_lists_nothing() {
        let s = standing(&device(), None, "ws-a", false);
        assert_eq!(
            s,
            WorkspaceStanding {
                state: StandingState::Free,
                claims: Vec::new(),
                reserved_by: None,
                waiting: 0,
            }
        );
        let s = standing(&device(), Some(&state(Vec::new())), "ws-a", true);
        assert_eq!(s.state, StandingState::Free);
    }

    #[test]
    fn a_hold_of_this_workspace_is_mine_with_its_claim() {
        let held = state(vec![claim("c1", ClaimKind::Hold, "ws-a")]);
        let s = standing(&device(), Some(&held), "ws-a", false);
        assert_eq!(s.state, StandingState::Mine);
        assert_eq!(
            s.claims,
            vec![StandingClaim {
                claim_id: "c1".into(),
                kind: ClaimKind::Hold,
                workspace_id: "ws-a".into(),
                workspace_path: "/work/ws-a".into(),
                holder_pid: Some(42),
                since_ms: 1_000,
            }]
        );
        assert_eq!(s.reserved_by, None);
        // The same hold, seen from another workspace.
        assert_eq!(
            standing(&device(), Some(&held), "ws-b", false).state,
            StandingState::Foreign
        );
    }

    #[test]
    fn a_reservation_names_its_workspace() {
        let reserved = state(vec![claim("r1", ClaimKind::Reservation, "ws-a")]);
        let mine = standing(&device(), Some(&reserved), "ws-a", false);
        assert_eq!(mine.state, StandingState::Mine);
        assert_eq!(
            mine.reserved_by,
            Some(StandingWorkspace {
                workspace_id: "ws-a".into(),
                workspace_path: "/work/ws-a".into(),
            })
        );
        let theirs = standing(&device(), Some(&reserved), "ws-b", false);
        assert_eq!(theirs.state, StandingState::Foreign);
        assert_eq!(theirs.reserved_by, mine.reserved_by);
        // Reserved by this workspace, leased by another: foreign.
        let both = state(vec![
            claim("r1", ClaimKind::Reservation, "ws-a"),
            claim("c2", ClaimKind::Lease, "ws-b"),
        ]);
        assert_eq!(
            standing(&device(), Some(&both), "ws-a", false).state,
            StandingState::Foreign
        );
    }

    #[test]
    fn waiting_requests_are_counted() {
        let mut held = state(vec![claim("c1", ClaimKind::Hold, "ws-a")]);
        for n in 0..2 {
            held.waiting.push(WaitingRequest {
                request_id: format!("r{n}"),
                ticket: n,
                workspace_path: "/work/ws-b".into(),
                kind: ClaimKind::Lease,
                since_ms: 2_000,
            });
        }
        let s = standing(&device(), Some(&held), "ws-b", false);
        assert_eq!((s.state, s.waiting), (StandingState::Foreign, 2));
    }

    #[test]
    fn a_takeover_in_progress_wins() {
        let mut held = state(vec![claim("c1", ClaimKind::Hold, "ws-a")]);
        held.seizing = true;
        for mine in ["ws-a", "ws-b"] {
            assert_eq!(
                standing(&device(), Some(&held), mine, false).state,
                StandingState::TakingOver,
                "{mine}"
            );
        }
    }

    #[test]
    fn agent_device_sessions_count_by_their_workspace() {
        let ours = with_session(Some("ws-a"));
        assert_eq!(
            standing(&ours, None, "ws-a", false).state,
            StandingState::Mine
        );
        assert_eq!(
            standing(&ours, None, "ws-b", false).state,
            StandingState::Foreign
        );
        // A session of no registered workspace is someone else's.
        assert_eq!(
            standing(&with_session(None), None, "ws-a", false).state,
            StandingState::Foreign
        );
        // Sessions are not hostler claims: they are not listed.
        assert!(standing(&ours, None, "ws-a", false).claims.is_empty());
        // H1c-1: only the device's own sessions count, never a stale copy in the claims state.
        let mut stale = state(Vec::new());
        stale.foreign = vec![crate::contract::claims::ForeignClaim {
            workspace_id: Some("ws-b".into()),
            ..fixtures::foreign()
        }];
        assert_eq!(
            standing(&ours, Some(&stale), "ws-a", false).state,
            StandingState::Mine
        );
        assert_eq!(
            standing(&device(), Some(&stale), "ws-a", false).state,
            StandingState::Free
        );
    }

    #[test]
    fn a_claim_end_being_checked_is_checking_or_unknown() {
        let checking = DeviceInfo {
            checking_sessions: true,
            ..device()
        };
        assert_eq!(
            standing(&checking, None, "ws-a", false).state,
            StandingState::Checking
        );
        assert_eq!(
            standing(&checking, None, "ws-a", true).state,
            StandingState::Unknown
        );
        // A claim says more than the wait for a read.
        let held = state(vec![claim("c1", ClaimKind::Hold, "ws-a")]);
        assert_eq!(
            standing(&checking, Some(&held), "ws-a", true).state,
            StandingState::Mine
        );
    }
}
