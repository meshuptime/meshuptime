//! A user's mutable state as append-only events, reduced deterministically per field
//! (design § Users and their state). Each event row is written once by one node, so
//! concurrent edits of different fields on different nodes both survive.

use super::{AuthDomainError, PermissionSet, Profile, Role, UserStatus, Username};
use crate::ids::{NodeId, OperationId, PrincipalId, UserEventId, UserId};
use crate::monitor::Author;
use crate::time::{ClockError, MAX_CLOCK_MS, RevisionClock, TimestampMs, next_clock};

/// The identity row: written once at creation; the username is scrubbed (`None`) when the
/// user is deleted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserIdentity {
    pub user_id: UserId,
    pub username: Option<Username>,
    pub created_at: TimestampMs,
    pub created_by_node: NodeId,
    pub created_by: PrincipalId,
    pub created_op: Option<OperationId>,
}

/// One field change. `kind`/`value` are the stored columns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UserChange {
    Role(Role),
    Status(UserStatus),
    Profile(Profile),
    /// Sessions created before this instant are invalid ("sign out everywhere").
    SessionsRevokedBefore(TimestampMs),
    /// Sessions, API tokens and enrollment tokens created before this instant are invalid.
    CredentialsRevokedBefore(TimestampMs),
}

impl UserChange {
    pub const fn kind(&self) -> &'static str {
        match self {
            UserChange::Role(_) => "role",
            UserChange::Status(_) => "status",
            UserChange::Profile(_) => "profile",
            UserChange::SessionsRevokedBefore(_) => "sessions_revoked_before",
            UserChange::CredentialsRevokedBefore(_) => "credentials_revoked_before",
        }
    }

    pub fn value(&self) -> String {
        match self {
            UserChange::Role(r) => r.as_str().to_string(),
            UserChange::Status(s) => s.as_str().to_string(),
            UserChange::Profile(p) => p.canonical_json(),
            UserChange::SessionsRevokedBefore(t) | UserChange::CredentialsRevokedBefore(t) => {
                t.0.to_string()
            }
        }
    }

    /// Parses stored columns, accepting only the canonical form this build writes.
    pub fn parse(kind: &str, value: &str) -> Result<UserChange, AuthDomainError> {
        let bad = |m: &str| AuthDomainError::InvalidEvent(format!("{kind}: {m}"));
        match kind {
            "role" => Role::parse(value).map(UserChange::Role),
            "status" => UserStatus::parse(value).map(UserChange::Status),
            "profile" => {
                let profile: Profile =
                    serde_json::from_str(value).map_err(|_| bad("not a profile object"))?;
                profile.validate()?;
                if profile.canonical_json() != value {
                    return Err(bad("not in canonical form"));
                }
                Ok(UserChange::Profile(profile))
            }
            "sessions_revoked_before" | "credentials_revoked_before" => {
                let ms: i64 = value.parse().map_err(|_| bad("not an integer"))?;
                if ms.to_string() != value || !(0..=MAX_CLOCK_MS).contains(&ms) {
                    return Err(bad("not a canonical timestamp"));
                }
                Ok(if kind == "sessions_revoked_before" {
                    UserChange::SessionsRevokedBefore(TimestampMs(ms))
                } else {
                    UserChange::CredentialsRevokedBefore(TimestampMs(ms))
                })
            }
            _ => Err(bad("unknown kind")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserEvent {
    pub event_id: UserEventId,
    pub user_id: UserId,
    pub clock: RevisionClock,
    pub change: UserChange,
    pub author: Author,
    pub created_at: TimestampMs,
}

/// Clock for a new event: `max(now, latest + 1)`, so an edit made after seeing another
/// always sorts after it.
pub fn next_user_clock(
    events: &[UserEvent],
    now: TimestampMs,
) -> Result<RevisionClock, ClockError> {
    next_clock(events.iter().map(|e| e.clock).max(), now)
}

/// The current state of one user, reduced from its identity and events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserState {
    pub identity: UserIdentity,
    pub role: Option<Role>,
    pub status: UserStatus,
    pub profile: Profile,
    pub sessions_revoked_before: Option<TimestampMs>,
    pub credentials_revoked_before: Option<TimestampMs>,
    pub last_clock: Option<RevisionClock>,
}

impl UserState {
    /// Role and profile: last writer wins by `(clock, event_id)`. Status: any `deleted` is
    /// terminal, otherwise last writer wins, and no status at all means `disabled` (fail
    /// closed). Cutoffs: the maximum. Events of other users are ignored.
    pub fn reduce(identity: UserIdentity, events: &[UserEvent]) -> UserState {
        let mine: Vec<&UserEvent> = events
            .iter()
            .filter(|e| e.user_id == identity.user_id)
            .collect();
        let latest = |pick: &dyn Fn(&UserChange) -> bool| {
            mine.iter()
                .filter(|e| pick(&e.change))
                .max_by_key(|e| (e.clock, e.event_id))
                .map(|e| e.change.clone())
        };
        let role = match latest(&|c| matches!(c, UserChange::Role(_))) {
            Some(UserChange::Role(r)) => Some(r),
            _ => None,
        };
        let deleted = mine
            .iter()
            .any(|e| e.change == UserChange::Status(UserStatus::Deleted));
        let status = if deleted {
            UserStatus::Deleted
        } else {
            match latest(&|c| matches!(c, UserChange::Status(_))) {
                Some(UserChange::Status(s)) => s,
                _ => UserStatus::Disabled,
            }
        };
        // A deleted user has no personal data, even when a profile edit made elsewhere before
        // the deletion replicates in afterwards.
        let profile = match latest(&|c| matches!(c, UserChange::Profile(_))) {
            Some(UserChange::Profile(p)) if !deleted => p,
            _ => Profile::default(),
        };
        let sessions_revoked_before = mine
            .iter()
            .filter_map(|e| match e.change {
                UserChange::SessionsRevokedBefore(t) => Some(t),
                _ => None,
            })
            .max();
        let credentials_revoked_before = mine
            .iter()
            .filter_map(|e| match e.change {
                UserChange::CredentialsRevokedBefore(t) => Some(t),
                _ => None,
            })
            .max();
        let last_clock = mine.iter().map(|e| e.clock).max();
        UserState {
            identity,
            role,
            status,
            profile,
            sessions_revoked_before,
            credentials_revoked_before,
            last_clock,
        }
    }

    pub fn is_active(&self) -> bool {
        self.status == UserStatus::Active
    }

    /// The role's permissions while active; nothing otherwise.
    pub fn permissions(&self) -> PermissionSet {
        match (self.is_active(), self.role) {
            (true, Some(role)) => role.permissions(),
            _ => PermissionSet::none(),
        }
    }

    /// An API or enrollment token created at `created_at` survives the credential cutoff.
    pub fn credential_valid(&self, created_at: TimestampMs) -> bool {
        self.credentials_revoked_before
            .is_none_or(|cut| created_at >= cut)
    }

    /// A session created at `created_at` survives both cutoffs.
    pub fn session_valid(&self, created_at: TimestampMs) -> bool {
        self.credential_valid(created_at)
            && self
                .sessions_revoked_before
                .is_none_or(|cut| created_at >= cut)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::{Profile, Role, UserStatus, Username};
    use crate::ids::{NodeId, PrincipalId, UserEventId, UserId};
    use crate::monitor::Author;
    use crate::time::{RevisionClock, TimestampMs};
    use proptest::prelude::*;
    use uuid::Uuid;

    fn user(n: u128) -> UserId {
        UserId::from_uuid(Uuid::from_u128(n))
    }

    fn identity(n: u128) -> UserIdentity {
        UserIdentity {
            user_id: user(n),
            username: Some(Username::parse(&format!("user{n}")).unwrap()),
            created_at: TimestampMs(1),
            created_by_node: NodeId::from_uuid(Uuid::from_u128(7)),
            created_by: PrincipalId::new("bootstrap-admin").unwrap(),
            created_op: None,
        }
    }

    fn ev(id: u128, u: u128, clock: i64, change: UserChange) -> UserEvent {
        UserEvent {
            event_id: UserEventId::from_uuid(Uuid::from_u128(id)),
            user_id: user(u),
            clock: RevisionClock(clock),
            change,
            author: Author {
                node_id: NodeId::from_uuid(Uuid::from_u128(7)),
                principal: PrincipalId::new("bootstrap-admin").unwrap(),
            },
            created_at: TimestampMs(clock),
        }
    }

    fn reduce(events: &[UserEvent]) -> UserState {
        UserState::reduce(identity(1), events)
    }

    #[test]
    fn last_writer_wins_by_clock_then_id() {
        let a = ev(1, 1, 100, UserChange::Role(Role::Admin));
        let b = ev(2, 1, 200, UserChange::Role(Role::Editor));
        assert_eq!(reduce(&[a.clone(), b.clone()]).role, Some(Role::Editor));
        assert_eq!(reduce(&[b, a]).role, Some(Role::Editor));
        let c = ev(5, 1, 300, UserChange::Role(Role::Viewer));
        let d = ev(9, 1, 300, UserChange::Role(Role::Admin));
        assert_eq!(reduce(&[d.clone(), c.clone()]).role, Some(Role::Admin));
        assert_eq!(reduce(&[c, d]).role, Some(Role::Admin));
    }

    #[test]
    fn delete_is_terminal() {
        let s = reduce(&[
            ev(1, 1, 100, UserChange::Status(UserStatus::Deleted)),
            ev(2, 1, 200, UserChange::Status(UserStatus::Active)),
            ev(3, 1, 50, UserChange::Role(Role::Admin)),
        ]);
        assert_eq!(s.status, UserStatus::Deleted);
        assert!(!s.is_active());
        assert!(s.permissions().is_empty());
    }

    #[test]
    fn cutoff_takes_maximum() {
        let s = reduce(&[
            ev(1, 1, 1, UserChange::SessionsRevokedBefore(TimestampMs(300))),
            ev(2, 1, 2, UserChange::SessionsRevokedBefore(TimestampMs(200))),
            ev(
                3,
                1,
                1,
                UserChange::CredentialsRevokedBefore(TimestampMs(900)),
            ),
            ev(
                4,
                1,
                2,
                UserChange::CredentialsRevokedBefore(TimestampMs(800)),
            ),
        ]);
        assert_eq!(s.sessions_revoked_before, Some(TimestampMs(300)));
        assert_eq!(s.credentials_revoked_before, Some(TimestampMs(900)));
    }

    #[test]
    fn credential_cutoff_also_ends_sessions() {
        let s = reduce(&[ev(
            1,
            1,
            1,
            UserChange::CredentialsRevokedBefore(TimestampMs(500)),
        )]);
        assert!(!s.session_valid(TimestampMs(499)));
        assert!(!s.credential_valid(TimestampMs(499)));
        assert!(s.session_valid(TimestampMs(500)));
        assert!(s.credential_valid(TimestampMs(500)));
        let s = reduce(&[ev(
            1,
            1,
            1,
            UserChange::SessionsRevokedBefore(TimestampMs(600)),
        )]);
        assert!(s.credential_valid(TimestampMs(550)));
        assert!(!s.session_valid(TimestampMs(550)));
    }

    #[test]
    fn fail_closed_without_status_or_role() {
        let s = reduce(&[]);
        assert_eq!(s.status, UserStatus::Disabled);
        assert_eq!(s.role, None);
        assert!(s.permissions().is_empty());
        assert_eq!(s.profile, Profile::default());
        assert_eq!(s.last_clock, None);
        let s = reduce(&[ev(1, 1, 1, UserChange::Status(UserStatus::Active))]);
        assert!(s.is_active());
        assert!(s.permissions().is_empty(), "no role, no permissions");
        let s = reduce(&[
            ev(1, 1, 1, UserChange::Status(UserStatus::Active)),
            ev(2, 1, 1, UserChange::Role(Role::Viewer)),
        ]);
        assert_eq!(s.permissions(), Role::Viewer.permissions());
    }

    #[test]
    fn other_users_events_ignored() {
        let s = reduce(&[
            ev(1, 2, 100, UserChange::Status(UserStatus::Active)),
            ev(2, 2, 100, UserChange::Role(Role::Admin)),
        ]);
        assert_eq!(s.status, UserStatus::Disabled);
        assert_eq!(s.role, None);
        assert_eq!(s.last_clock, None);
    }

    #[test]
    fn change_parse_round_trip_and_rejects_noncanonical() {
        let changes = [
            UserChange::Role(Role::Editor),
            UserChange::Status(UserStatus::Disabled),
            UserChange::Profile(Profile {
                display_name: Some("Ada".into()),
                email: Some("ada@example.com".into()),
            }),
            UserChange::Profile(Profile::default()),
            UserChange::SessionsRevokedBefore(TimestampMs(1_700_000_000_000)),
            UserChange::CredentialsRevokedBefore(TimestampMs(0)),
        ];
        for c in changes {
            assert_eq!(UserChange::parse(c.kind(), &c.value()).unwrap(), c);
        }
        for (kind, value) in [
            ("profile", "{ \"display_name\": null, \"email\": null }"),
            ("profile", r#"{"email":null,"display_name":null}"#),
            ("profile", r#"{"display_name":"","email":null}"#),
            ("mfa", "x"),
            ("role", "root"),
            ("status", "banned"),
            ("sessions_revoked_before", "01"),
            ("sessions_revoked_before", "-1"),
            ("credentials_revoked_before", "x"),
            ("credentials_revoked_before", "99999999999999999"),
        ] {
            assert!(UserChange::parse(kind, value).is_err(), "{kind}={value}");
        }
    }

    #[test]
    fn next_clock_follows_latest() {
        let events = [
            ev(1, 1, 500, UserChange::Role(Role::Admin)),
            ev(2, 1, 20, UserChange::Status(UserStatus::Active)),
        ];
        assert_eq!(
            next_user_clock(&events, TimestampMs(100)).unwrap(),
            RevisionClock(501)
        );
        assert_eq!(
            next_user_clock(&events, TimestampMs(900)).unwrap(),
            RevisionClock(900)
        );
        assert_eq!(
            next_user_clock(&[], TimestampMs(5)).unwrap(),
            RevisionClock(5)
        );
    }

    fn arb_change() -> impl Strategy<Value = UserChange> {
        prop_oneof![
            prop::sample::select(Role::ALL.to_vec()).prop_map(UserChange::Role),
            prop::sample::select(vec![
                UserStatus::Active,
                UserStatus::Disabled,
                UserStatus::Deleted
            ])
            .prop_map(UserChange::Status),
            prop::option::of(prop::sample::select(vec!["A", "B"])).prop_map(|n| {
                UserChange::Profile(Profile {
                    display_name: n.map(str::to_string),
                    email: None,
                })
            }),
            (0i64..5).prop_map(|t| UserChange::SessionsRevokedBefore(TimestampMs(t * 100))),
            (0i64..5).prop_map(|t| UserChange::CredentialsRevokedBefore(TimestampMs(t * 100))),
        ]
    }

    fn arb_events() -> impl Strategy<Value = (Vec<UserEvent>, Vec<UserEvent>)> {
        prop::collection::vec((1u128..=2, 0i64..5, arb_change()), 0..12)
            .prop_map(|raw| {
                raw.into_iter()
                    .enumerate()
                    .map(|(i, (u, clock, change))| ev(i as u128 + 1, u, clock, change))
                    .collect::<Vec<_>>()
            })
            .prop_flat_map(|v| (Just(v.clone()), Just(v).prop_shuffle()))
    }

    proptest! {
        #[test]
        fn reduction_is_order_independent((events, shuffled) in arb_events()) {
            let a = reduce(&events);
            let mut reversed = events.clone();
            reversed.reverse();
            prop_assert_eq!(&a, &reduce(&reversed));
            prop_assert_eq!(&a, &reduce(&shuffled));
        }
    }
}
