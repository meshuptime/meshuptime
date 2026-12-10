//! Scopes (`resource:access`), permission sets and the three install-wide roles.

use super::AuthDomainError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt;

/// An API resource group that permissions are granted on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Resource {
    Monitors,
    Nodes,
    Mesh,
    System,
    Users,
    Tokens,
    Audit,
    Incidents,
    Notifications,
    StatusPages,
    Announcements,
}

impl Resource {
    pub const fn as_str(self) -> &'static str {
        match self {
            Resource::Monitors => "monitors",
            Resource::Nodes => "nodes",
            Resource::Mesh => "mesh",
            Resource::System => "system",
            Resource::Users => "users",
            Resource::Tokens => "tokens",
            Resource::Audit => "audit",
            Resource::Incidents => "incidents",
            Resource::Notifications => "notifications",
            Resource::StatusPages => "status_pages",
            Resource::Announcements => "announcements",
        }
    }
}

/// `write` implies `read`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Access {
    Read,
    Write,
}

/// One grantable permission. Only these nineteen exist; the declaration order is the canonical
/// order everywhere (`Scope::ALL`, `PermissionSet::scopes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Scope {
    MonitorsRead,
    MonitorsWrite,
    NodesRead,
    MeshRead,
    /// Admit and revoke mesh nodes.
    MeshWrite,
    SystemRead,
    UsersRead,
    UsersWrite,
    TokensRead,
    TokensWrite,
    AuditRead,
    IncidentsRead,
    IncidentsWrite,
    NotificationsRead,
    NotificationsWrite,
    StatusPagesRead,
    StatusPagesWrite,
    AnnouncementsRead,
    AnnouncementsWrite,
}

impl Scope {
    pub const ALL: [Scope; 19] = [
        Scope::MonitorsRead,
        Scope::MonitorsWrite,
        Scope::NodesRead,
        Scope::MeshRead,
        Scope::MeshWrite,
        Scope::SystemRead,
        Scope::UsersRead,
        Scope::UsersWrite,
        Scope::TokensRead,
        Scope::TokensWrite,
        Scope::AuditRead,
        Scope::IncidentsRead,
        Scope::IncidentsWrite,
        Scope::NotificationsRead,
        Scope::NotificationsWrite,
        Scope::StatusPagesRead,
        Scope::StatusPagesWrite,
        Scope::AnnouncementsRead,
        Scope::AnnouncementsWrite,
    ];

    pub const fn resource(self) -> Resource {
        match self {
            Scope::MonitorsRead | Scope::MonitorsWrite => Resource::Monitors,
            Scope::NodesRead => Resource::Nodes,
            Scope::MeshRead | Scope::MeshWrite => Resource::Mesh,
            Scope::SystemRead => Resource::System,
            Scope::UsersRead | Scope::UsersWrite => Resource::Users,
            Scope::TokensRead | Scope::TokensWrite => Resource::Tokens,
            Scope::AuditRead => Resource::Audit,
            Scope::IncidentsRead | Scope::IncidentsWrite => Resource::Incidents,
            Scope::NotificationsRead | Scope::NotificationsWrite => Resource::Notifications,
            Scope::StatusPagesRead | Scope::StatusPagesWrite => Resource::StatusPages,
            Scope::AnnouncementsRead | Scope::AnnouncementsWrite => Resource::Announcements,
        }
    }

    pub const fn access(self) -> Access {
        match self {
            Scope::MonitorsWrite
            | Scope::MeshWrite
            | Scope::UsersWrite
            | Scope::TokensWrite
            | Scope::IncidentsWrite
            | Scope::NotificationsWrite
            | Scope::StatusPagesWrite
            | Scope::AnnouncementsWrite => Access::Write,
            _ => Access::Read,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Scope::MonitorsRead => "monitors:read",
            Scope::MonitorsWrite => "monitors:write",
            Scope::NodesRead => "nodes:read",
            Scope::MeshRead => "mesh:read",
            Scope::MeshWrite => "mesh:write",
            Scope::SystemRead => "system:read",
            Scope::UsersRead => "users:read",
            Scope::UsersWrite => "users:write",
            Scope::TokensRead => "tokens:read",
            Scope::TokensWrite => "tokens:write",
            Scope::AuditRead => "audit:read",
            Scope::IncidentsRead => "incidents:read",
            Scope::IncidentsWrite => "incidents:write",
            Scope::NotificationsRead => "notifications:read",
            Scope::NotificationsWrite => "notifications:write",
            Scope::StatusPagesRead => "status_pages:read",
            Scope::StatusPagesWrite => "status_pages:write",
            Scope::AnnouncementsRead => "announcements:read",
            Scope::AnnouncementsWrite => "announcements:write",
        }
    }

    /// The read scope a write scope implies.
    const fn implied_read(self) -> Option<Scope> {
        match self {
            Scope::MonitorsWrite => Some(Scope::MonitorsRead),
            Scope::MeshWrite => Some(Scope::MeshRead),
            Scope::UsersWrite => Some(Scope::UsersRead),
            Scope::TokensWrite => Some(Scope::TokensRead),
            Scope::IncidentsWrite => Some(Scope::IncidentsRead),
            Scope::NotificationsWrite => Some(Scope::NotificationsRead),
            Scope::StatusPagesWrite => Some(Scope::StatusPagesRead),
            Scope::AnnouncementsWrite => Some(Scope::AnnouncementsRead),
            _ => None,
        }
    }

    pub fn parse(s: &str) -> Result<Scope, AuthDomainError> {
        Scope::ALL
            .into_iter()
            .find(|scope| scope.as_str() == s)
            .ok_or_else(|| AuthDomainError::InvalidScope(s.to_string()))
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TryFrom<String> for Scope {
    type Error = AuthDomainError;

    fn try_from(s: String) -> Result<Self, AuthDomainError> {
        Scope::parse(&s)
    }
}

impl From<Scope> for String {
    fn from(s: Scope) -> String {
        s.as_str().to_string()
    }
}

/// A set of scopes, kept expanded (a write scope always brings its read scope), so
/// `allows` is a plain membership test.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PermissionSet(BTreeSet<Scope>);

impl PermissionSet {
    pub fn of(scopes: &[Scope]) -> PermissionSet {
        let mut set = BTreeSet::new();
        for &scope in scopes {
            set.insert(scope);
            if let Some(read) = scope.implied_read() {
                set.insert(read);
            }
        }
        PermissionSet(set)
    }

    pub fn all() -> PermissionSet {
        PermissionSet::of(&Scope::ALL)
    }

    pub fn none() -> PermissionSet {
        PermissionSet::default()
    }

    pub fn allows(&self, scope: Scope) -> bool {
        self.0.contains(&scope)
    }

    pub fn intersection(&self, other: &PermissionSet) -> PermissionSet {
        PermissionSet(self.0.intersection(&other.0).copied().collect())
    }

    /// In `Scope::ALL` order.
    pub fn scopes(&self) -> Vec<Scope> {
        self.0.iter().copied().collect()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// An install-wide role (one team per install).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Admin,
    Editor,
    Viewer,
}

impl Role {
    pub const ALL: [Role; 3] = [Role::Admin, Role::Editor, Role::Viewer];

    pub const fn as_str(self) -> &'static str {
        match self {
            Role::Admin => "admin",
            Role::Editor => "editor",
            Role::Viewer => "viewer",
        }
    }

    pub fn parse(s: &str) -> Result<Role, AuthDomainError> {
        Role::ALL
            .into_iter()
            .find(|r| r.as_str() == s)
            .ok_or_else(|| AuthDomainError::InvalidRole(s.to_string()))
    }

    /// Viewers read; editors also write monitors, incidents, status pages and announcements; admins hold
    /// every scope. Notification channels and notifications are for admins only, to read as
    /// well: a channel shows its webhook URL (which may carry a token) and its recipients.
    pub fn permissions(self) -> PermissionSet {
        use Scope as S;
        match self {
            Role::Viewer => PermissionSet::of(&[
                S::MonitorsRead,
                S::NodesRead,
                S::MeshRead,
                S::SystemRead,
                S::IncidentsRead,
                S::StatusPagesRead,
                S::AnnouncementsRead,
            ]),
            Role::Editor => PermissionSet::of(&[
                S::MonitorsWrite,
                S::NodesRead,
                S::MeshRead,
                S::SystemRead,
                S::IncidentsWrite,
                S::StatusPagesWrite,
                S::AnnouncementsWrite,
            ]),
            Role::Admin => PermissionSet::all(),
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_round_trip_and_rejects_unknown() {
        for s in Scope::ALL {
            assert_eq!(Scope::parse(&s.to_string()).unwrap(), s);
        }
        for bad in [
            "monitors:delete",
            "nodes:write",
            "MONITORS:READ",
            "",
            "monitors",
            ":read",
        ] {
            assert!(Scope::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn write_implies_read() {
        let p = PermissionSet::of(&[Scope::MonitorsWrite]);
        assert!(p.allows(Scope::MonitorsRead));
        assert!(p.allows(Scope::MonitorsWrite));
        assert!(!p.allows(Scope::UsersRead));
    }

    #[test]
    fn role_matrix() {
        use Scope as S;
        assert_eq!(
            Role::Viewer.permissions().scopes(),
            vec![
                S::MonitorsRead,
                S::NodesRead,
                S::MeshRead,
                S::SystemRead,
                S::IncidentsRead,
                S::StatusPagesRead,
                S::AnnouncementsRead,
            ]
        );
        assert_eq!(
            Role::Editor.permissions().scopes(),
            vec![
                S::MonitorsRead,
                S::MonitorsWrite,
                S::NodesRead,
                S::MeshRead,
                S::SystemRead,
                S::IncidentsRead,
                S::IncidentsWrite,
                S::StatusPagesRead,
                S::StatusPagesWrite,
                S::AnnouncementsRead,
                S::AnnouncementsWrite,
            ]
        );
        assert_eq!(Role::Admin.permissions().scopes(), Scope::ALL.to_vec());
    }

    #[test]
    fn roles_grant_the_new_scopes() {
        use Scope as S;
        for (scope, text) in [
            (S::IncidentsRead, "incidents:read"),
            (S::IncidentsWrite, "incidents:write"),
            (S::NotificationsRead, "notifications:read"),
            (S::NotificationsWrite, "notifications:write"),
            (S::StatusPagesRead, "status_pages:read"),
            (S::StatusPagesWrite, "status_pages:write"),
        ] {
            assert_eq!(scope.as_str(), text);
            assert_eq!(Scope::parse(text).unwrap(), scope);
            assert!(Scope::ALL.contains(&scope));
        }
        let viewer = Role::Viewer.permissions();
        let editor = Role::Editor.permissions();
        let admin = Role::Admin.permissions();
        for read in [S::IncidentsRead, S::StatusPagesRead] {
            assert!(viewer.allows(read) && editor.allows(read) && admin.allows(read));
        }
        for write in [S::IncidentsWrite, S::StatusPagesWrite] {
            assert!(!viewer.allows(write) && editor.allows(write) && admin.allows(write));
        }
        // Only admins read or manage channels and notifications: channels show webhook URLs
        // (which may carry tokens) and email recipients.
        for scope in [S::NotificationsRead, S::NotificationsWrite] {
            assert!(!viewer.allows(scope) && !editor.allows(scope) && admin.allows(scope));
        }
        // Write implies read.
        assert!(PermissionSet::of(&[S::NotificationsWrite]).allows(S::NotificationsRead));
        assert_eq!(S::StatusPagesWrite.access(), Access::Write);
        assert_eq!(S::NotificationsRead.resource(), Resource::Notifications);
    }

    #[test]
    fn roles_grant_announcement_scopes() {
        use Scope as S;
        for (scope, text) in [
            (S::AnnouncementsRead, "announcements:read"),
            (S::AnnouncementsWrite, "announcements:write"),
        ] {
            assert_eq!(scope.as_str(), text);
            assert_eq!(Scope::parse(text).unwrap(), scope);
            assert_eq!(scope.resource(), Resource::Announcements);
        }
        assert_eq!(S::AnnouncementsWrite.access(), Access::Write);
        assert_eq!(S::AnnouncementsRead.access(), Access::Read);
        let (viewer, editor, admin) = (
            Role::Viewer.permissions(),
            Role::Editor.permissions(),
            Role::Admin.permissions(),
        );
        assert!(viewer.allows(S::AnnouncementsRead) && !viewer.allows(S::AnnouncementsWrite));
        assert!(editor.allows(S::AnnouncementsRead) && editor.allows(S::AnnouncementsWrite));
        assert!(admin.allows(S::AnnouncementsRead) && admin.allows(S::AnnouncementsWrite));
        assert!(PermissionSet::of(&[S::AnnouncementsWrite]).allows(S::AnnouncementsRead));
        // Pages and announcements are granted apart.
        assert!(!PermissionSet::of(&[S::AnnouncementsWrite]).allows(S::StatusPagesRead));
        assert!(!PermissionSet::of(&[S::StatusPagesWrite]).allows(S::AnnouncementsRead));
    }

    #[test]
    fn scope_list_round_trips() {
        assert_eq!(Scope::ALL.len(), 19);
        let mut seen = std::collections::BTreeSet::new();
        for s in Scope::ALL {
            assert!(seen.insert(s.as_str()));
            assert_eq!(Scope::parse(s.as_str()).unwrap(), s);
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<Scope>(&json).unwrap(), s);
        }
        // The declaration order is the canonical order.
        let mut sorted = Scope::ALL.to_vec();
        sorted.sort();
        assert_eq!(sorted, Scope::ALL.to_vec());
    }

    #[test]
    fn intersection_caps_token_scopes_by_role() {
        let token = PermissionSet::of(&[Scope::MonitorsWrite, Scope::UsersWrite]);
        assert_eq!(
            token.intersection(&Role::Editor.permissions()).scopes(),
            vec![Scope::MonitorsRead, Scope::MonitorsWrite]
        );
        assert!(PermissionSet::none().is_empty());
        assert_eq!(PermissionSet::all().scopes(), Scope::ALL.to_vec());
    }

    #[test]
    fn roles_and_scopes_serialize_as_strings() {
        assert_eq!(
            serde_json::to_string(&Scope::UsersWrite).unwrap(),
            "\"users:write\""
        );
        assert_eq!(
            serde_json::from_str::<Scope>("\"audit:read\"").unwrap(),
            Scope::AuditRead
        );
        assert!(serde_json::from_str::<Scope>("\"audit:write\"").is_err());
        assert_eq!(serde_json::to_string(&Role::Editor).unwrap(), "\"editor\"");
        assert_eq!(Role::parse("viewer").unwrap(), Role::Viewer);
        assert!(Role::parse("root").is_err());
        assert_eq!(Scope::TokensWrite.resource(), Resource::Tokens);
        assert_eq!(Scope::TokensWrite.access(), Access::Write);
    }
}
