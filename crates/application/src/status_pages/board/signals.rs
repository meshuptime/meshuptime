//! Public watches carry only a digest. The authenticated hub gets page and announcement
//! changes after a complete board pass, including clock-driven changes between writes.
use super::{StatusBoard, View};
use crate::{EventHub, Topic};
use meshuptime_domain::ids::{ConfigDocEventId, ConfigDocId};
use meshuptime_domain::status::{AnnouncementState, Severity};
use meshuptime_domain::time::TimestampMs;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use tokio::sync::{broadcast, watch};
use tokio_util::sync::CancellationToken;

pub(super) type AnnouncementMark = (ConfigDocEventId, AnnouncementState, Severity);
pub(super) type Change = (Topic, &'static str, Value);
pub(super) struct PageWatch {
    routes: BTreeSet<String>,
    digest: watch::Sender<String>,
}

pub(super) fn update_watches(old: &View, new: &mut View) {
    let mut owned: BTreeMap<_, BTreeSet<String>> = BTreeMap::new();
    for (slug, page) in &new.by_slug {
        owned
            .entry(page.page_id)
            .or_default()
            .insert(format!("/{slug}"));
    }
    for (domain, page) in &new.by_domain {
        owned
            .entry(page.page_id)
            .or_default()
            .insert(domain.clone());
    }
    for (id, routes) in owned {
        let Some(page) = new.pages.get(&id) else {
            continue;
        };
        let digest = match old.watches.get(&id).filter(|w| w.routes == routes) {
            Some(w) => w.digest.clone(),
            // A lost route must end its old streams even when the same page remains
            // published elsewhere. Reconnecting clients resolve ownership again.
            None => watch::channel(page.status_etag.clone()).0,
        };
        new.watches.insert(id, PageWatch { routes, digest });
    }
}

pub(super) fn notify_watches(view: &View) {
    for (id, w) in &view.watches {
        let digest = &view.pages[id].status_etag;
        w.digest.send_if_modified(|seen| {
            if seen == digest {
                return false;
            }
            seen.clone_from(digest);
            true
        });
    }
}

pub(super) fn diff(old: &View, new: &View, at: TimestampMs) -> Vec<Change> {
    let at = at.to_rfc3339();
    let mut changes = Vec::new();
    for (id, p) in &new.pages {
        if old.pages.get(id).is_some_and(|o| {
            o.version == p.version
                && o.status_etag == p.status_etag
                && o.summary.overall == p.summary.overall
        }) {
            continue;
        }
        changes.push((
            Topic::StatusPages,
            "status_page.changed",
            json!({
                "id":id, "slug":p.summary.page.slug, "public":p.public,
                "overall":p.summary.overall, "etag":p.version, "at":at,
            }),
        ));
    }
    for id in old.pages.keys().filter(|id| !new.pages.contains_key(id)) {
        changes.push((
            Topic::StatusPages,
            "status_page.removed",
            json!({"id":id,"at":at}),
        ));
    }
    if changes.len() > 128 {
        changes.clear();
        changes.push((Topic::StatusPages, "status_pages.reload", json!({})));
    }
    let start = changes.len();
    for (id, mark) in &new.announcements {
        if old.announcements.get(id) == Some(mark) {
            continue;
        }
        changes.push((
            Topic::Announcements,
            "announcement.changed",
            json!({
                "id":id, "state":mark.1.as_str(), "severity":mark.2.as_str(), "at":at,
            }),
        ));
    }
    for id in old
        .announcements
        .keys()
        .filter(|id| !new.announcements.contains_key(id))
    {
        changes.push((
            Topic::Announcements,
            "announcement.removed",
            json!({"id":id,"at":at}),
        ));
    }
    if changes.len() - start > 128 {
        changes.truncate(start);
        changes.push((Topic::Announcements, "announcements.reload", json!({})));
    }
    changes
}

impl StatusBoard {
    /// Subscribe only while this published page owns the route used to reach it: `/slug`
    /// for a default host, a normalized domain for a custom host.
    pub fn status_at(&self, id: ConfigDocId, route: &str) -> Option<watch::Receiver<String>> {
        let view = self.view();
        let watch = view.watches.get(&id)?;
        watch
            .routes
            .contains(route)
            .then(|| watch.digest.subscribe())
    }

    /// Attach before starting the board. Its first complete pass establishes the baseline.
    pub fn status_page_source(
        &self,
        hub: Arc<EventHub>,
        cancel: CancellationToken,
    ) -> impl Future<Output = ()> + Send + 'static {
        let mut changes = self.changes.subscribe();
        async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    result = changes.recv() => match result {
                        Ok(batch) => for (topic, kind, data) in batch.iter() {
                            hub.publish(*topic, kind, data.clone());
                        },
                        Err(broadcast::error::RecvError::Closed) => break,
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            hub.publish(Topic::StatusPages, "status_pages.reload", json!({}));
                            hub.publish(Topic::Announcements, "announcements.reload", json!({}));
                        }
                    }
                }
            }
        }
    }
}
