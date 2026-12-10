//! Test helpers: a local HTTP receiver that records requests and answers from a script,
//! a policy that opens loopback, and notification builders.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::{HttpSender, NotifierSecrets};
use axum::{
    Router,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use meshuptime_domain::ids::{ConfigDocId, MonitorId, NodeId};
use meshuptime_domain::notify::{
    ChannelSpec, ChannelTarget, MonitorSelector, Notification, NotifyOn, Payload, default_events,
    render_test,
};
use meshuptime_domain::time::TimestampMs;
use meshuptime_probe::{GuardedResolver, LookupError, NameLookup, TargetPolicy};
use std::collections::{BTreeMap, VecDeque};
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub struct Recorded {
    pub headers: HeaderMap,
    pub body: Vec<u8>,
}

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(&'static str, String)>,
    pub body: String,
}

impl Reply {
    pub fn status(status: u16) -> Reply {
        Reply {
            status,
            headers: Vec::new(),
            body: String::new(),
        }
    }
    pub fn with_header(mut self, name: &'static str, value: &str) -> Reply {
        self.headers.push((name, value.to_string()));
        self
    }
    pub fn with_body(mut self, body: &str) -> Reply {
        self.body = body.to_string();
        self
    }
}

#[derive(Clone)]
struct Shared {
    recorded: Arc<Mutex<Vec<Recorded>>>,
    script: Arc<Mutex<VecDeque<Reply>>>,
}

/// Listens on 127.0.0.1; answers from `script` (then 200).
pub struct Receiver {
    pub addr: SocketAddr,
    shared: Shared,
}

impl Receiver {
    pub async fn start(script: Vec<Reply>) -> Receiver {
        let shared = Shared {
            recorded: Arc::default(),
            script: Arc::new(Mutex::new(script.into())),
        };
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        Receiver { addr, shared }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.addr)
    }

    pub fn requests(&self) -> usize {
        self.shared.recorded.lock().unwrap().len()
    }

    pub fn request(&self, n: usize) -> (HeaderMap, Vec<u8>) {
        let r = self.shared.recorded.lock().unwrap();
        (r[n].headers.clone(), r[n].body.clone())
    }

    pub fn json(&self, n: usize) -> serde_json::Value {
        serde_json::from_slice(&self.request(n).1).unwrap()
    }
}

async fn handle(State(s): State<Shared>, headers: HeaderMap, body: Bytes) -> Response {
    s.recorded.lock().unwrap().push(Recorded {
        headers,
        body: body.to_vec(),
    });
    let reply = s
        .script
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or_else(|| Reply::status(200));
    let mut response = (
        StatusCode::from_u16(reply.status).unwrap(),
        reply.body.clone(),
    )
        .into_response();
    for (name, value) in &reply.headers {
        response.headers_mut().insert(*name, value.parse().unwrap());
    }
    response
}

struct Lookup(BTreeMap<&'static str, IpAddr>);

impl NameLookup for Lookup {
    fn lookup_ip<'a>(
        &'a self,
        host: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<Vec<IpAddr>, LookupError>> {
        let answer = self
            .0
            .get(host)
            .map(|ip| vec![*ip])
            .ok_or(LookupError::NoSuchName);
        Box::pin(async move { answer })
    }
}

/// `internal.test` resolves to 127.0.0.1.
pub fn resolver(policy: TargetPolicy) -> GuardedResolver {
    let names = [("internal.test", "127.0.0.1".parse().unwrap())];
    GuardedResolver::new(policy, Arc::new(Lookup(names.into_iter().collect())))
}

pub fn loopback_policy() -> TargetPolicy {
    TargetPolicy::allowing(vec!["127.0.0.0/8".parse().unwrap()])
}

pub fn sender(policy: TargetPolicy) -> Arc<HttpSender> {
    Arc::new(HttpSender::new(resolver(policy)).unwrap())
}

pub fn secrets(entries: &[(&str, &str)]) -> Arc<NotifierSecrets> {
    let mut files = Vec::new();
    let mut refs = BTreeMap::new();
    for (name, value) in entries {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        f.write_all(value.as_bytes()).unwrap();
        refs.insert(name.to_string(), f.path().to_path_buf());
        files.push(f);
    }
    Arc::new(NotifierSecrets::load(&refs).unwrap())
}

pub fn channel(target: ChannelTarget) -> ChannelSpec {
    ChannelSpec {
        name: "ops".into(),
        enabled: true,
        target,
        monitors: MonitorSelector::All,
        events: default_events(),
    }
}

pub fn notification(title: &str, text: &str) -> Notification {
    let mut n = Notification::for_test(
        ConfigDocId::from_uuid(Uuid::from_u128(7)),
        Uuid::from_u128(9),
        NodeId::from_uuid(Uuid::from_u128(1)),
        TimestampMs(1_800_000_000_000),
        render_test(TimestampMs(1_800_000_000_000)),
    );
    n.payload = Payload {
        title: title.into(),
        text: text.into(),
        status: NotifyOn::Opened,
        incident_id: None,
        occurred_at: TimestampMs(1_800_000_000_000),
    };
    n.on = NotifyOn::Opened;
    n.monitor_ids = vec![MonitorId::from_uuid(Uuid::from_u128(3))];
    n
}

/// The notification of an announcement's publication (announcement 5, a `warning` with a
/// window), as the outbox writes it.
pub fn announcement_notification() -> Notification {
    meshuptime_storage::contract::announcement_notification(41, 5, 7, 1_800_000_000_000)
}
