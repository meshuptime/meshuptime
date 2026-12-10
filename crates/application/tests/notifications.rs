#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The channel and notification services over the in-memory store, with a fixed clock.

use meshuptime_application::{
    AppError, ChannelService, ChannelView, Clock, NotificationFilter, NotificationOrder,
    NotificationService, NotificationState, RequestContext, UuidV7Ids,
};
use meshuptime_domain::ids::{ConfigDocId, NotificationId, PrincipalId};
use meshuptime_domain::notify::{
    ChannelSpec, ChannelTarget, MonitorSelector, Notification, NotificationSource, NotifyOn,
    Outcome, default_events, render_test,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_storage::contract::{attempt, node_id, node_notifiers, notification};
use meshuptime_storage::memory::MemoryStore;
use meshuptime_storage::{AlertingState, AlertingWrite};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

const T0: i64 = 1_800_000_000_000;
const DAY: i64 = 24 * 60 * 60 * 1000;

struct FixedClock(AtomicI64);
impl Clock for FixedClock {
    fn now(&self) -> TimestampMs {
        TimestampMs(self.0.load(Ordering::SeqCst))
    }
}

struct Fixture {
    store: Arc<MemoryStore>,
    channels: ChannelService,
    notifications: NotificationService,
}

fn fixture() -> Fixture {
    fixture_at(T0)
}

/// A node's fixture: its own store and clock.
fn fixture_at(now: i64) -> Fixture {
    let store = Arc::new(MemoryStore::new());
    let clock = Arc::new(FixedClock(AtomicI64::new(now)));
    let ids = Arc::new(UuidV7Ids);
    Fixture {
        channels: ChannelService::new(store.clone(), clock.clone(), ids.clone()),
        notifications: NotificationService::new(store.clone(), clock, ids),
        store,
    }
}

fn ctx(key: Option<&str>) -> RequestContext {
    RequestContext {
        principal: PrincipalId::new("bootstrap-admin").unwrap(),
        node_id: node_id(900),
        idempotency_key: key.map(str::to_string),
        method: "POST",
        route: "/api/v1/channels",
    }
}

fn webhook(name: &str) -> ChannelSpec {
    ChannelSpec {
        name: name.into(),
        enabled: true,
        target: ChannelTarget::Webhook {
            url: "https://example.com/hook".into(),
            secret_ref: None,
        },
        monitors: MonitorSelector::All,
        events: default_events(),
    }
}

fn slack(name: &str, url_ref: &str) -> ChannelSpec {
    ChannelSpec {
        target: ChannelTarget::Slack {
            url_ref: url_ref.into(),
        },
        ..webhook(name)
    }
}

async fn put(f: &Fixture, writes: Vec<AlertingWrite>) {
    for batch in meshuptime_storage::pack_alerting(writes).unwrap() {
        f.store.apply_alerting(&batch).await.unwrap();
    }
}

#[tokio::test]
async fn channel_crud_with_if_match() {
    let f = fixture();
    let created: ChannelView = f
        .channels
        .create(&ctx(None), webhook("ops"))
        .await
        .unwrap()
        .view;
    assert_eq!(created.spec.name, "ops");
    assert_eq!(created.created_at, TimestampMs(T0));
    assert_eq!(f.channels.get(created.id).await.unwrap().etag, created.etag);
    let (listed, next) = f.channels.list(None, 10).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(next, None);

    // A replace with the current etag moves the etag.
    let replaced = f
        .channels
        .replace(&ctx(None), created.id, webhook("ops-2"), Some(created.etag))
        .await
        .unwrap();
    assert_eq!(replaced.spec.name, "ops-2");
    assert_ne!(replaced.etag, created.etag);
    assert_eq!(replaced.created_at, created.created_at);
    assert_eq!(f.channels.get(created.id).await.unwrap().spec.name, "ops-2");

    // The old etag is stale for replace and delete alike.
    let stale = f
        .channels
        .replace(&ctx(None), created.id, webhook("x"), Some(created.etag))
        .await;
    assert!(
        matches!(stale, Err(AppError::EtagMismatch { ref current }) if *current == replaced.etag.to_string()),
        "{stale:?}"
    );
    assert!(matches!(
        f.channels
            .delete(&ctx(None), created.id, Some(created.etag))
            .await,
        Err(AppError::EtagMismatch { .. })
    ));
    assert_eq!(f.channels.get(created.id).await.unwrap().spec.name, "ops-2");

    // Without If-Match the write goes through; an invalid spec is the caller's mistake.
    let bad = f
        .channels
        .replace(&ctx(None), created.id, webhook(""), None)
        .await;
    assert!(matches!(bad, Err(AppError::InvalidInput { .. })), "{bad:?}");
    f.channels
        .delete(&ctx(None), created.id, Some(replaced.etag))
        .await
        .unwrap();
    assert!(matches!(
        f.channels.get(created.id).await,
        Err(AppError::NotFound)
    ));
    assert!(f.channels.list(None, 10).await.unwrap().0.is_empty());
    assert!(matches!(
        f.channels.delete(&ctx(None), created.id, None).await,
        Err(AppError::NotFound)
    ));
    assert!(matches!(
        f.channels
            .replace(&ctx(None), created.id, webhook("again"), None)
            .await,
        Err(AppError::NotFound)
    ));
}

#[tokio::test]
async fn list_pages_by_document_id() {
    let f = fixture();
    let mut ids = Vec::new();
    for n in 0..5 {
        ids.push(
            f.channels
                .create(&ctx(None), webhook(&format!("c{n}")))
                .await
                .unwrap()
                .view
                .id,
        );
    }
    ids.sort();
    let (first, next) = f.channels.list(None, 2).await.unwrap();
    assert_eq!(
        first.iter().map(|v| v.id).collect::<Vec<_>>(),
        ids[..2].to_vec()
    );
    assert_eq!(next, Some(ids[1]));
    let (rest, next) = f.channels.list(next, 10).await.unwrap();
    assert_eq!(
        rest.iter().map(|v| v.id).collect::<Vec<_>>(),
        ids[2..].to_vec()
    );
    assert_eq!(next, None);
}

#[tokio::test]
async fn a_keyed_create_replays_and_a_different_body_is_refused() {
    let f = fixture();
    let first = f
        .channels
        .create(&ctx(Some("k1")), webhook("ops"))
        .await
        .unwrap()
        .view;
    let again = f
        .channels
        .create(&ctx(Some("k1")), webhook("ops"))
        .await
        .unwrap()
        .view;
    assert_eq!((again.id, again.etag), (first.id, first.etag));
    assert_eq!(f.channels.list(None, 10).await.unwrap().0.len(), 1);
    assert!(matches!(
        f.channels.create(&ctx(Some("k1")), webhook("other")).await,
        Err(AppError::IdempotencyKeyReused)
    ));
    // Another key is another channel.
    let other = f
        .channels
        .create(&ctx(Some("k2")), webhook("ops"))
        .await
        .unwrap()
        .view;
    assert_ne!(other.id, first.id);
}

/// A keyed create retried on another node before the first one's rows replicated writes the
/// same first `set` (same id, so the same ETag): the union holds one.
#[tokio::test]
async fn a_keyed_create_retried_on_another_node_writes_the_same_first_event() {
    let a = fixture_at(T0);
    let b = fixture_at(T0 + 60_000);
    let on = |n: u128| RequestContext {
        node_id: node_id(n),
        ..ctx(Some("k-node"))
    };
    let from_a = a.channels.create(&on(1), webhook("ops")).await.unwrap();
    let from_b = b.channels.create(&on(2), webhook("ops")).await.unwrap();
    assert!(from_a.created && from_b.created);
    assert_eq!(from_a.view.id, from_b.view.id);
    assert_eq!(from_a.view.etag, from_b.view.etag);

    // Replication catches up.
    let id = from_a.view.id;
    let mut writes = Vec::new();
    for f in [&a, &b] {
        for doc in f
            .store
            .config_docs(meshuptime_domain::config_doc::DocType::Channel)
            .await
            .unwrap()
        {
            writes.push(AlertingWrite::InsertDoc(doc.unwrap()));
        }
        for e in f.store.config_doc_events(&[id]).await.unwrap() {
            writes.push(AlertingWrite::InsertDocEvent(e.unwrap()));
        }
    }
    for f in [&a, &b] {
        put(f, writes.clone()).await;
        let events = f.store.config_doc_events(&[id]).await.unwrap();
        assert_eq!(events.len(), 1, "{events:?}");
        assert_eq!(f.channels.get(id).await.unwrap().etag, from_a.view.etag);
    }
}

#[tokio::test]
async fn deliverable_by_lists_only_nodes_that_cover_the_channel() {
    let f = fixture();
    put(
        &f,
        vec![
            AlertingWrite::PutNodeNotifiers(node_notifiers(1, &["slack-ops"], false, 1)),
            AlertingWrite::PutNodeNotifiers(node_notifiers(2, &["other"], false, 1)),
            AlertingWrite::PutNodeNotifiers(node_notifiers(3, &[], true, 1)),
        ],
    )
    .await;
    let slack_view = f
        .channels
        .create(&ctx(None), slack("slack", "slack-ops"))
        .await
        .unwrap()
        .view;
    assert_eq!(slack_view.deliverable_by, vec![node_id(1)]);
    // The view carries the ref name and nothing else about the secret.
    assert_eq!(
        slack_view.spec.target,
        ChannelTarget::Slack {
            url_ref: "slack-ops".into()
        }
    );
    // A webhook without a signing secret needs nothing: every node.
    let hook = f
        .channels
        .create(&ctx(None), webhook("hook"))
        .await
        .unwrap()
        .view;
    assert_eq!(
        hook.deliverable_by,
        vec![node_id(1), node_id(2), node_id(3)]
    );
    // Email needs SMTP.
    let mail = f
        .channels
        .create(
            &ctx(None),
            ChannelSpec {
                target: ChannelTarget::Email {
                    to: vec!["ops@example.com".into()],
                },
                ..webhook("mail")
            },
        )
        .await
        .unwrap()
        .view;
    assert_eq!(mail.deliverable_by, vec![node_id(3)]);
    // get and list agree.
    assert_eq!(
        f.channels.get(slack_view.id).await.unwrap().deliverable_by,
        vec![node_id(1)]
    );
}

#[tokio::test]
async fn test_send_creates_a_test_notification() {
    let f = fixture();
    let channel = f
        .channels
        .create(&ctx(None), webhook("ops"))
        .await
        .unwrap()
        .view;
    let sent = f.channels.test(&ctx(None), channel.id).await.unwrap();
    assert!(sent.created);
    let id = sent.id;
    let n = f.store.notification(&id).await.unwrap().unwrap().unwrap();
    assert!(matches!(n.source, NotificationSource::Test { .. }));
    assert_eq!(
        (n.on, n.channel_id, n.created_at, n.created_by_node),
        (NotifyOn::Test, channel.id, TimestampMs(T0), node_id(900))
    );
    assert!(n.monitor_ids.is_empty());
    assert!(n.payload.text.contains("Test notification from meshuptime"));
    assert!(n.payload.text.contains("ops"));

    // Unkeyed sends are distinct; a keyed replay is the same notification.
    assert_ne!(
        f.channels.test(&ctx(None), channel.id).await.unwrap().id,
        id
    );
    let k1 = f.channels.test(&ctx(Some("t")), channel.id).await.unwrap();
    assert!(k1.created);
    let replay = f.channels.test(&ctx(Some("t")), channel.id).await.unwrap();
    assert_eq!(replay.id, k1.id);
    assert!(!replay.created, "a keyed replay queues nothing new");

    let missing = ConfigDocId::from_uuid(uuid::Uuid::from_u128(77));
    assert!(matches!(
        f.channels.test(&ctx(None), missing).await,
        Err(AppError::NotFound)
    ));
}

fn ch(n: u128) -> ConfigDocId {
    meshuptime_storage::contract::doc_id(n)
}

#[tokio::test]
async fn retry_requeues_a_dead_notification() {
    let f = fixture();
    let dead = notification(1, 1, T0 - 1000);
    let failed = notification(2, 1, T0 - 900);
    let delivered = notification(3, 1, T0 - 800);
    put(
        &f,
        vec![
            AlertingWrite::InsertNotification(dead.clone()),
            AlertingWrite::InsertNotification(failed.clone()),
            AlertingWrite::InsertNotification(delivered.clone()),
            AlertingWrite::InsertAttempt(attempt(
                1,
                &dead.notification_id,
                T0 - 500,
                Outcome::Dead,
            )),
            AlertingWrite::InsertAttempt(attempt(
                2,
                &failed.notification_id,
                T0 - 500,
                Outcome::Failed,
            )),
            AlertingWrite::InsertAttempt(attempt(
                3,
                &delivered.notification_id,
                T0 - 500,
                Outcome::Delivered,
            )),
        ],
    )
    .await;
    let state_of = |id: NotificationId| {
        let svc = &f.notifications;
        async move {
            let (rows, _) = svc
                .list(
                    NotificationFilter::default(),
                    NotificationOrder::Oldest,
                    None,
                    100,
                )
                .await
                .unwrap();
            rows.into_iter().find(|r| r.id == id).unwrap()
        }
    };
    assert_eq!(
        state_of(dead.notification_id.clone()).await.state,
        NotificationState::Dead
    );

    let view = f
        .notifications
        .retry(&ctx(None), &dead.notification_id)
        .await
        .unwrap();
    assert_eq!(view.state, NotificationState::Pending);
    assert_eq!(view.next_attempt_at, Some(TimestampMs(T0)));
    assert_eq!(
        state_of(dead.notification_id.clone()).await.state,
        NotificationState::Pending
    );
    // The requeue is an attempt row from this node.
    let rows = f
        .store
        .attempts(std::slice::from_ref(&dead.notification_id))
        .await
        .unwrap();
    let last = rows.into_iter().map(Result::unwrap).next_back().unwrap();
    assert_eq!(
        (last.outcome, last.node_id),
        (Outcome::Requeued, node_id(900))
    );

    // Failed is retryable; pending and delivered are not; unknown is not found.
    assert_eq!(
        f.notifications
            .retry(&ctx(None), &failed.notification_id)
            .await
            .unwrap()
            .state,
        NotificationState::Pending
    );
    for id in [&dead.notification_id, &delivered.notification_id] {
        assert!(matches!(
            f.notifications.retry(&ctx(None), id).await,
            Err(AppError::Conflict {
                code: "notification-not-failed"
            })
        ));
    }
    assert!(matches!(
        f.notifications
            .retry(
                &ctx(None),
                &NotificationId::parse(&"ab".repeat(16)).unwrap()
            )
            .await,
        Err(AppError::NotFound)
    ));
}

/// The dispatcher sends a notification with no attempt yet at its next pass, whatever the row's
/// `created_at` says (that is its writer's clock): the API says it is due now.
#[tokio::test]
async fn a_notification_without_attempts_is_due_now() {
    let f = fixture();
    let ahead = notification(1, 1, T0 + 3_600_000); // written by a node whose clock runs ahead
    let behind = notification(2, 1, T0 - 3000);
    let retried = notification(3, 1, T0 - 2000);
    put(
        &f,
        vec![
            AlertingWrite::InsertNotification(ahead.clone()),
            AlertingWrite::InsertNotification(behind.clone()),
            AlertingWrite::InsertNotification(retried.clone()),
            AlertingWrite::InsertAttempt(attempt(
                1,
                &retried.notification_id,
                T0 - 1000,
                Outcome::Retry,
            )),
        ],
    )
    .await;
    let (rows, _) = f
        .notifications
        .list(
            NotificationFilter::default(),
            NotificationOrder::Oldest,
            None,
            100,
        )
        .await
        .unwrap();
    let due = |n: &meshuptime_domain::notify::Notification| {
        rows.iter()
            .find(|r| r.id == n.notification_id)
            .unwrap()
            .next_attempt_at
    };
    assert_eq!(due(&ahead), Some(TimestampMs(T0)));
    assert_eq!(due(&behind), Some(TimestampMs(T0)));
    // A retry waits for its backoff (15-30 s for the first), from the attempt.
    let retry_at = due(&retried).unwrap().0;
    assert!(
        (T0 - 1000 + 15_000..=T0 - 1000 + 30_000).contains(&retry_at),
        "{retry_at}"
    );
}

#[tokio::test]
async fn listing_filters_by_state_and_channel_and_pages_oldest_first() {
    let f = fixture();
    let rows = [
        notification(1, 1, T0 - 5000),    // dead, channel 1
        notification(2, 1, T0 - 4000),    // delivered, channel 1
        notification(3, 2, T0 - 3000),    // pending (no attempts), channel 2
        notification(4, 2, T0 - 2000),    // dead, channel 2
        notification(5, 1, T0 - 8 * DAY), // outside the window
    ];
    let mut writes: Vec<AlertingWrite> = rows
        .iter()
        .cloned()
        .map(AlertingWrite::InsertNotification)
        .collect();
    writes.push(AlertingWrite::InsertAttempt(attempt(
        1,
        &rows[0].notification_id,
        T0 - 4500,
        Outcome::Dead,
    )));
    writes.push(AlertingWrite::InsertAttempt(attempt(
        2,
        &rows[1].notification_id,
        T0 - 3500,
        Outcome::Delivered,
    )));
    writes.push(AlertingWrite::InsertAttempt(attempt(
        4,
        &rows[3].notification_id,
        T0 - 1500,
        Outcome::Dead,
    )));
    put(&f, writes).await;
    let ids = |v: &[meshuptime_application::NotificationView]| {
        v.iter().map(|r| r.id.clone()).collect::<Vec<_>>()
    };
    let id = |i: usize| rows[i].notification_id.clone();

    // Oldest first, the last 7 days only.
    let (all, next) = f
        .notifications
        .list(
            NotificationFilter::default(),
            NotificationOrder::Oldest,
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(ids(&all), vec![id(0), id(1), id(2), id(3)]);
    assert_eq!(next, None);
    assert_eq!(all[0].channel_id, ch(1));
    assert_eq!(all[0].on, NotifyOn::Opened);
    assert!(all[0].incident_id.is_some());
    assert_eq!(all[0].attempts, 1);
    assert_eq!(all[0].last_detail.as_deref(), Some("status 503"));
    assert_eq!(all[2].attempts, 0);
    assert_eq!(all[2].last_detail, None);

    let by_state = |s| NotificationFilter {
        state: Some(s),
        ..NotificationFilter::default()
    };
    let (dead, _) = f
        .notifications
        .list(
            by_state(NotificationState::Dead),
            NotificationOrder::Oldest,
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(ids(&dead), vec![id(0), id(3)]);
    let (pending, _) = f
        .notifications
        .list(
            by_state(NotificationState::Pending),
            NotificationOrder::Oldest,
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(ids(&pending), vec![id(2)]);
    assert_eq!(pending[0].next_attempt_at, Some(TimestampMs(T0)), "due now");
    let (on_two, _) = f
        .notifications
        .list(
            NotificationFilter {
                channel: Some(ch(2)),
                ..NotificationFilter::default()
            },
            NotificationOrder::Oldest,
            None,
            100,
        )
        .await
        .unwrap();
    assert_eq!(ids(&on_two), vec![id(2), id(3)]);

    // Paging resumes after the last row returned, filters included.
    let (page, next) = f
        .notifications
        .list(
            by_state(NotificationState::Dead),
            NotificationOrder::Oldest,
            None,
            1,
        )
        .await
        .unwrap();
    assert_eq!(ids(&page), vec![id(0)]);
    let (page, next) = f
        .notifications
        .list(
            by_state(NotificationState::Dead),
            NotificationOrder::Oldest,
            next,
            1,
        )
        .await
        .unwrap();
    assert_eq!(ids(&page), vec![id(3)]);
    assert_eq!(next, None);
}

#[tokio::test]
async fn listing_newest_first_pages_backwards_and_filters_by_event() {
    let f = fixture();
    let rows = [
        notification(1, 1, T0 - 5000),
        notification(2, 1, T0 - 4000),
        notification(3, 2, T0 - 3000),
        notification(4, 2, T0 - 2000),
        notification(5, 1, T0 - 8 * DAY), // outside the window
    ];
    let test = Notification::for_test(
        ch(1),
        uuid::Uuid::from_u128(77),
        node_id(1),
        TimestampMs(T0 - 3500),
        render_test(TimestampMs(T0 - 3500)),
    );
    let mut writes: Vec<AlertingWrite> = rows
        .iter()
        .cloned()
        .map(AlertingWrite::InsertNotification)
        .collect();
    writes.push(AlertingWrite::InsertNotification(test.clone()));
    put(&f, writes).await;
    let id = |i: usize| rows[i].notification_id.clone();
    let ids = |v: &[meshuptime_application::NotificationView]| {
        v.iter().map(|r| r.id.clone()).collect::<Vec<_>>()
    };
    let newest = |filter: NotificationFilter, after, limit| {
        f.notifications
            .list(filter, NotificationOrder::Newest, after, limit)
    };

    // Newest first, the last 7 days only.
    let (all, next) = newest(NotificationFilter::default(), None, 100)
        .await
        .unwrap();
    assert_eq!(
        ids(&all),
        vec![id(3), id(2), test.notification_id.clone(), id(1), id(0)]
    );
    assert_eq!(next, None);

    // Pages go on backwards from the last row returned.
    let (page, next) = newest(NotificationFilter::default(), None, 2)
        .await
        .unwrap();
    assert_eq!(ids(&page), vec![id(3), id(2)]);
    let (page, next) = newest(NotificationFilter::default(), next, 2)
        .await
        .unwrap();
    assert_eq!(ids(&page), vec![test.notification_id.clone(), id(1)]);
    let (page, next) = newest(NotificationFilter::default(), next, 2)
        .await
        .unwrap();
    assert_eq!(ids(&page), vec![id(0)]);
    assert_eq!(next, None);

    // By event, in either order, with the other filters.
    let on = |on| NotificationFilter {
        on: Some(on),
        ..NotificationFilter::default()
    };
    let (tests, _) = newest(on(NotifyOn::Test), None, 100).await.unwrap();
    assert_eq!(ids(&tests), vec![test.notification_id.clone()]);
    let (opened, _) = f
        .notifications
        .list(on(NotifyOn::Opened), NotificationOrder::Oldest, None, 100)
        .await
        .unwrap();
    assert_eq!(ids(&opened), vec![id(0), id(1), id(2), id(3)]);
    let (none, _) = newest(on(NotifyOn::Resolved), None, 100).await.unwrap();
    assert!(none.is_empty());
    let (on_two, _) = newest(
        NotificationFilter {
            channel: Some(ch(2)),
            on: Some(NotifyOn::Opened),
            ..NotificationFilter::default()
        },
        None,
        1,
    )
    .await
    .unwrap();
    assert_eq!(ids(&on_two), vec![id(3)]);
}

#[tokio::test]
async fn notifications_filter_by_announcement() {
    use meshuptime_storage::contract::{announcement_notification, doc_id};
    let f = fixture();
    // Announcement 3 to channels 1 and 2, announcement 4 to channel 1, an incident's row.
    let rows = [
        announcement_notification(31, 3, 1, T0 - 4000),
        announcement_notification(31, 3, 2, T0 - 4000),
        announcement_notification(41, 4, 1, T0 - 3000),
        notification(5, 1, T0 - 2000),
    ];
    put(
        &f,
        rows.iter()
            .cloned()
            .map(AlertingWrite::InsertNotification)
            .collect(),
    )
    .await;
    let list = |filter: NotificationFilter, order| {
        let n = &f.notifications;
        async move { n.list(filter, order, None, 100).await.unwrap().0 }
    };
    let of = |a: u128| NotificationFilter {
        announcement: Some(doc_id(a)),
        ..NotificationFilter::default()
    };
    let mut three: Vec<NotificationId> = rows[..2]
        .iter()
        .map(|n| n.notification_id.clone())
        .collect();
    three.sort();
    let got = list(of(3), NotificationOrder::Oldest).await;
    assert_eq!(got.iter().map(|v| v.id.clone()).collect::<Vec<_>>(), three);
    for v in &got {
        assert_eq!(v.announcement_id, Some(doc_id(3)));
        assert_eq!(v.incident_id, None);
        assert_eq!(v.on, NotifyOn::Announcement);
    }
    let newest = list(of(4), NotificationOrder::Newest).await;
    assert_eq!(newest.len(), 1);
    assert_eq!(newest[0].id, rows[2].notification_id);
    // Filters combine: announcement 3 on channel 2 only.
    let narrow = NotificationFilter {
        channel: Some(ch(2)),
        ..of(3)
    };
    let got = list(narrow, NotificationOrder::Oldest).await;
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].id, rows[1].notification_id);
    // An unknown announcement, or an incident's id used as one, matches nothing.
    assert!(list(of(9), NotificationOrder::Oldest).await.is_empty());
    // Every row names its source: the incident's has no announcement.
    let all = list(NotificationFilter::default(), NotificationOrder::Oldest).await;
    assert_eq!(all.len(), 4);
    assert_eq!(all[3].announcement_id, None);
    assert!(all[3].incident_id.is_some());
    // By event: `announcement`.
    let by_event = NotificationFilter {
        on: Some(NotifyOn::Announcement),
        ..NotificationFilter::default()
    };
    assert_eq!(list(by_event, NotificationOrder::Oldest).await.len(), 3);
}
