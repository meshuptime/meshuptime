//! Who owns a contested slug or domain (design D4).
//!
//! A write checks the slug and domains against the live pages one node sees, but two sides of
//! a partition can each accept the same claim. After the heal every node computes the same
//! owner from the same documents: among the live pages that claim a value (drafts included),
//! the one with the smallest `(created_at, doc_id)`. The others are conflicted on it.

use super::StatusPageSpec;
use crate::config_doc::ConfigDocIdentity;
use crate::ids::ConfigDocId;
use crate::time::TimestampMs;
use std::collections::BTreeMap;

/// What a page claims: its slug, or one of its domains. The two never clash with each other.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ClaimField {
    Slug,
    Domain,
}

impl ClaimField {
    pub const fn as_str(&self) -> &'static str {
        match self {
            ClaimField::Slug => "slug",
            ClaimField::Domain => "domain",
        }
    }
}

/// A claim a page makes but another page owns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub field: ClaimField,
    pub value: String,
    pub owner: ConfigDocId,
}

/// The owner of every claim among a set of live pages.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claims {
    owners: BTreeMap<(ClaimField, String), (TimestampMs, ConfigDocId)>,
    /// Each page's claims, slug first, then its domains in order.
    by_page: BTreeMap<ConfigDocId, Vec<(ClaimField, String)>>,
}

impl Claims {
    /// Over every live page, drafts included; the order of `pages` does not matter.
    pub fn compute(pages: &[(ConfigDocIdentity, StatusPageSpec)]) -> Claims {
        let mut claims = Claims::default();
        for (identity, spec) in pages {
            let mine: Vec<(ClaimField, String)> =
                std::iter::once((ClaimField::Slug, spec.slug.as_str().to_string()))
                    .chain(
                        spec.domains
                            .iter()
                            .map(|d| (ClaimField::Domain, d.as_str().to_string())),
                    )
                    .collect();
            let key = (identity.created_at, identity.doc_id);
            for claim in &mine {
                claims
                    .owners
                    .entry(claim.clone())
                    .and_modify(|owner| *owner = (*owner).min(key))
                    .or_insert(key);
            }
            claims.by_page.insert(identity.doc_id, mine);
        }
        claims
    }

    /// The page that owns `value`, if any live page claims it.
    pub fn owner(&self, field: ClaimField, value: &str) -> Option<ConfigDocId> {
        self.owners
            .get(&(field, value.to_string()))
            .map(|(_, id)| *id)
    }

    pub fn slug_owner(&self, slug: &str) -> Option<ConfigDocId> {
        self.owner(ClaimField::Slug, slug)
    }

    pub fn domain_owner(&self, host: &str) -> Option<ConfigDocId> {
        self.owner(ClaimField::Domain, host)
    }

    /// The claims `page` makes that another page owns: slug first, then domains in order.
    pub fn conflicts(&self, page: ConfigDocId) -> Vec<Conflict> {
        self.by_page
            .get(&page)
            .into_iter()
            .flatten()
            .filter_map(|(field, value)| {
                let owner = self.owner(*field, value)?;
                (owner != page).then(|| Conflict {
                    field: *field,
                    value: value.clone(),
                    owner,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config_doc::{ConfigDocIdentity, DocType};
    use crate::ids::{ConfigDocId, MonitorId, NodeId, PrincipalId};
    use crate::status::{Component, Section, StatusPageInput, StatusPageSpec};
    use crate::time::TimestampMs;
    use proptest::prelude::*;
    use uuid::Uuid;

    fn id(n: u128) -> ConfigDocId {
        ConfigDocId::from_uuid(Uuid::from_u128(n))
    }

    fn identity(n: u128, created_at: i64) -> ConfigDocIdentity {
        ConfigDocIdentity {
            doc_id: id(n),
            doc_type: DocType::StatusPage,
            created_at: TimestampMs(created_at),
            created_by_node: NodeId::from_uuid(Uuid::from_u128(9)),
            created_by: PrincipalId::cli(),
            created_op: None,
        }
    }

    fn page(slug: &str, public: bool, domains: &[&str]) -> StatusPageSpec {
        StatusPageInput {
            slug: slug.into(),
            title: slug.into(),
            description: String::new(),
            home_url: None,
            public,
            uptime_days: 90,
            domains: domains.iter().map(ToString::to_string).collect(),
            sections: vec![Section {
                name: "s".into(),
                components: vec![Component {
                    monitor_id: MonitorId::from_uuid(Uuid::from_u128(1)),
                    name: "c".into(),
                }],
            }],
        }
        .into_spec()
        .unwrap()
    }

    #[test]
    fn claims_go_to_the_earliest_page_and_losers_report_conflicts() {
        let pages = vec![
            // A draft created first holds its claims.
            (identity(5, 100), page("status", false, &["a.example"])),
            (
                identity(2, 200),
                page("status", true, &["a.example", "b.example"]),
            ),
            // Created at the same instant as 2: the smaller id wins.
            (
                identity(3, 200),
                page("other", true, &["b.example", "c.example"]),
            ),
            (identity(1, 300), page("solo", true, &[])),
        ];
        let claims = Claims::compute(&pages);
        assert_eq!(claims.slug_owner("status"), Some(id(5)));
        assert_eq!(claims.slug_owner("other"), Some(id(3)));
        assert_eq!(claims.slug_owner("nobody"), None);
        assert_eq!(claims.domain_owner("a.example"), Some(id(5)));
        assert_eq!(claims.domain_owner("b.example"), Some(id(2)));
        assert_eq!(claims.domain_owner("c.example"), Some(id(3)));
        assert_eq!(claims.owner(ClaimField::Domain, "c.example"), Some(id(3)));
        // The namespaces are separate: a slug never clashes with a domain.
        assert_eq!(claims.owner(ClaimField::Domain, "status"), None);

        assert!(claims.conflicts(id(5)).is_empty());
        assert_eq!(
            claims.conflicts(id(2)),
            vec![
                Conflict {
                    field: ClaimField::Slug,
                    value: "status".into(),
                    owner: id(5),
                },
                Conflict {
                    field: ClaimField::Domain,
                    value: "a.example".into(),
                    owner: id(5),
                },
            ]
        );
        assert_eq!(
            claims.conflicts(id(3)),
            vec![Conflict {
                field: ClaimField::Domain,
                value: "b.example".into(),
                owner: id(2),
            }]
        );
        assert!(claims.conflicts(id(1)).is_empty());
        assert!(claims.conflicts(id(99)).is_empty(), "unknown page");
        assert_eq!(ClaimField::Slug.as_str(), "slug");
        assert_eq!(ClaimField::Domain.as_str(), "domain");

        // Deleting the owner (leaving it out) releases its claims at once.
        let claims = Claims::compute(&pages[1..]);
        assert_eq!(claims.slug_owner("status"), Some(id(2)));
        assert!(claims.conflicts(id(2)).is_empty());
    }

    proptest! {
        #[test]
        fn claims_do_not_depend_on_order(
            raw in prop::collection::vec(
                (1u128..40, 0i64..4, 0usize..3, prop::collection::vec(0usize..4, 0..3), any::<bool>()),
                0..12,
            ),
            seed in any::<u64>(),
        ) {
            let slugs = ["aa", "bb", "cc"];
            let hosts = ["a.example", "b.example", "c.example", "d.example"];
            let mut seen = std::collections::BTreeSet::new();
            let pages: Vec<(ConfigDocIdentity, StatusPageSpec)> = raw
                .into_iter()
                .filter(|(n, ..)| seen.insert(*n))
                .map(|(n, at, slug, domains, public)| {
                    let mut ds: Vec<&str> = domains.into_iter().map(|d| hosts[d]).collect();
                    ds.sort_unstable();
                    ds.dedup();
                    (identity(n, at), page(slugs[slug], public, &ds))
                })
                .collect();
            let mut shuffled = pages.clone();
            // A deterministic shuffle from the seed.
            let mut state = seed | 1;
            for i in (1..shuffled.len()).rev() {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let j = usize::try_from(state % (i as u64 + 1)).unwrap();
                shuffled.swap(i, j);
            }
            let (a, b) = (Claims::compute(&pages), Claims::compute(&shuffled));
            prop_assert_eq!(&a, &b);
            for (identity, spec) in &pages {
                prop_assert_eq!(a.conflicts(identity.doc_id), b.conflicts(identity.doc_id));
                // The owner of each claim is the earliest claimant.
                let earliest = pages
                    .iter()
                    .filter(|(_, s)| s.slug == spec.slug)
                    .map(|(i, _)| (i.created_at, i.doc_id))
                    .min()
                    .map(|(_, d)| d);
                prop_assert_eq!(a.slug_owner(spec.slug.as_str()), earliest);
            }
        }
    }
}
