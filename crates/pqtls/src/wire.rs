//! Watches the TLS handshake between two Corrosion peers on the wire.
//!
//! [`WireTap`] is a UDP relay placed between peers (a node advertises the tap as its
//! `external_addr`). QUIC protects Initial packets with keys derived from the client's first
//! destination connection ID, which travels in the clear (RFC 9001 §5.2). The tap can therefore
//! read the ClientHello and ServerHello:
//! - the offered and selected key exchange groups;
//! - the offered signature schemes;
//! - the cipher suite and TLS version;
//! - whether resumption (PSK) or early data was attempted.
//!
//! Everything after ServerHello is protected with handshake keys and stays opaque. 0-RTT packets
//! are counted by their header, which is not encrypted.

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustls::quic::{Keys, Version};
use rustls::{CipherSuite, NamedGroup, ProtocolVersion, Side, SignatureScheme};
use tokio::net::UdpSocket;
use tokio::task::{JoinHandle, JoinSet};

/// One QUIC connection through the tap: what the client sent and the server answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Flow {
    pub client: Option<SocketAddr>,
    pub client_hellos: Vec<ClientHello>,
    /// HelloRetryRequests and ServerHellos, in order.
    pub server_hellos: Vec<ServerHello>,
    pub zero_rtt_packets: usize,
    pub undecryptable_initial_packets: usize,
    pub datagrams_from_client: usize,
    pub datagrams_from_server: usize,
    /// Socket errors the relay saw on this client's path (and survived).
    pub relay_errors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientHello {
    pub cipher_suites: Vec<CipherSuite>,
    pub supported_versions: Vec<ProtocolVersion>,
    pub supported_groups: Vec<NamedGroup>,
    pub key_share_groups: Vec<NamedGroup>,
    pub signature_schemes: Vec<SignatureScheme>,
    pub offers_psk: bool,
    pub offers_early_data: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerHello {
    /// A HelloRetryRequest: the server asks for a key share in `key_share_group`.
    pub retry_request: bool,
    pub cipher_suite: CipherSuite,
    pub selected_version: Option<ProtocolVersion>,
    pub key_share_group: Option<NamedGroup>,
    pub psk_accepted: bool,
}

#[derive(Default)]
struct CryptoStream {
    pending: BTreeMap<u64, Vec<u8>>,
    data: Vec<u8>,
    consumed: usize,
}

impl CryptoStream {
    fn insert(&mut self, offset: u64, bytes: &[u8]) {
        self.pending.insert(offset, bytes.to_vec());
        while let Some((&offset, _)) = self.pending.first_key_value() {
            let have = self.data.len() as u64;
            if offset > have {
                break;
            }
            let Some((offset, bytes)) = self.pending.pop_first() else {
                break;
            };
            let skip = (have - offset) as usize;
            if skip < bytes.len() {
                self.data.extend_from_slice(&bytes[skip..]);
            }
        }
    }

    /// The next complete handshake message: (type, body).
    fn next_message(&mut self) -> Option<(u8, Vec<u8>)> {
        let rest = &self.data[self.consumed..];
        if rest.len() < 4 {
            return None;
        }
        let len = u32::from_be_bytes([0, rest[1], rest[2], rest[3]]) as usize;
        if rest.len() < 4 + len {
            return None;
        }
        let message = (rest[0], rest[4..4 + len].to_vec());
        self.consumed += 4 + len;
        Some(message)
    }
}

#[derive(Default)]
struct FlowState {
    flow: Flow,
    /// The client's first destination connection ID, from which Initial keys derive.
    dcid: Option<Vec<u8>>,
    /// Every connection ID either side has used on this connection.
    known_cids: Vec<Vec<u8>>,
    /// Initial keys as the server and as the client sees them: each side's `remote` keys open
    /// the other side's packets.
    keys: Option<(Keys, Keys)>,
    client_stream: CryptoStream,
    server_stream: CryptoStream,
    client_largest: Option<u64>,
    server_largest: Option<u64>,
}

type Flows = Arc<Mutex<Vec<FlowState>>>;

fn lock(flows: &Flows) -> MutexGuard<'_, Vec<FlowState>> {
    flows.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A UDP relay that records the handshakes passing through it.
pub struct WireTap {
    addr: SocketAddr,
    upstream: Arc<Mutex<Option<SocketAddr>>>,
    flows: Flows,
    task: JoinHandle<()>,
}

impl WireTap {
    /// Listens on 127.0.0.1; datagrams are dropped until [`WireTap::set_upstream`].
    pub async fn start() -> std::io::Result<WireTap> {
        let downstream = Arc::new(UdpSocket::bind("127.0.0.1:0").await?);
        let addr = downstream.local_addr()?;
        let upstream = Arc::new(Mutex::new(None));
        let flows = Flows::default();
        let task = tokio::spawn(relay(downstream, upstream.clone(), flows.clone()));
        Ok(WireTap {
            addr,
            upstream,
            flows,
            task,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Where datagrams from clients go.
    pub fn set_upstream(&self, upstream: SocketAddr) {
        *self.upstream.lock().unwrap_or_else(PoisonError::into_inner) = Some(upstream);
    }

    pub fn flows(&self) -> Vec<Flow> {
        lock(&self.flows).iter().map(|f| f.flow.clone()).collect()
    }
}

impl Drop for WireTap {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn relay(downstream: Arc<UdpSocket>, upstream: Arc<Mutex<Option<SocketAddr>>>, flows: Flows) {
    // Per client address: the upstream socket and the index of its current connection.
    let mut sessions: HashMap<SocketAddr, (Arc<UdpSocket>, Arc<AtomicUsize>)> = HashMap::new();
    let mut returns = JoinSet::new();
    let mut buf = vec![0u8; 65535];
    let new_flow = |flows: &mut Vec<FlowState>, client: SocketAddr| {
        flows.push(FlowState {
            flow: Flow {
                client: Some(client),
                ..Flow::default()
            },
            ..FlowState::default()
        });
        flows.len() - 1
    };
    loop {
        let (n, from) = match downstream.recv_from(&mut buf).await {
            Ok(received) => received,
            Err(_) => {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                continue;
            }
        };
        let target = *upstream.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(target) = target else { continue };
        let (socket, current) = match sessions.get(&from) {
            Some(session) => session.clone(),
            None => {
                let Ok(socket) = UdpSocket::bind("127.0.0.1:0").await else {
                    continue;
                };
                if socket.connect(target).await.is_err() {
                    continue;
                }
                let socket = Arc::new(socket);
                let current = Arc::new(AtomicUsize::new(new_flow(&mut lock(&flows), from)));
                sessions.insert(from, (socket.clone(), current.clone()));
                let (back, down, flows, index) = (
                    socket.clone(),
                    downstream.clone(),
                    flows.clone(),
                    current.clone(),
                );
                returns.spawn(async move {
                    let mut buf = vec![0u8; 65535];
                    loop {
                        // A connected UDP socket reports ICMP errors (the peer restarting) on
                        // recv: note them and keep relaying.
                        let n = match back.recv(&mut buf).await {
                            Ok(n) => n,
                            Err(e) => {
                                if let Some(state) =
                                    lock(&flows).get_mut(index.load(Ordering::SeqCst))
                                {
                                    state.flow.relay_errors.push(format!("upstream recv: {e}"));
                                }
                                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                                continue;
                            }
                        };
                        if let Some(state) = lock(&flows).get_mut(index.load(Ordering::SeqCst)) {
                            state.flow.datagrams_from_server += 1;
                            inspect_datagram(state, false, &buf[..n]);
                        }
                        let _ = down.send_to(&buf[..n], from).await;
                    }
                });
                (socket, current)
            }
        };
        {
            let mut all = lock(&flows);
            let mut index = current.load(Ordering::SeqCst);
            if all
                .get(index)
                .is_some_and(|state| starts_new_connection(state, &buf[..n]))
            {
                index = new_flow(&mut all, from);
                current.store(index, Ordering::SeqCst);
            }
            if let Some(state) = all.get_mut(index) {
                state.flow.datagrams_from_client += 1;
                inspect_datagram(state, true, &buf[..n]);
            }
        }
        if let Err(e) = socket.send(&buf[..n]).await
            && let Some(state) = lock(&flows).get_mut(current.load(Ordering::SeqCst))
        {
            state.flow.relay_errors.push(format!("upstream send: {e}"));
        }
    }
}

/// A client Initial addressed to a connection ID this connection never used: the client has
/// started a new connection from the same address.
fn starts_new_connection(state: &FlowState, datagram: &[u8]) -> bool {
    let Some(current) = &state.dcid else {
        return false;
    };
    let is_initial = datagram.first().is_some_and(|b| b & 0xf0 == 0xc0)
        && datagram.get(1..5) == Some(&[0, 0, 0, 1][..]);
    let dcid = datagram
        .get(5)
        .and_then(|len| datagram.get(6..6 + *len as usize));
    match (is_initial, dcid) {
        (true, Some(dcid)) => {
            dcid != current.as_slice() && !state.known_cids.iter().any(|c| c == dcid)
        }
        _ => false,
    }
}

fn varint(bytes: &[u8]) -> Option<(u64, usize)> {
    let first = *bytes.first()?;
    let len = 1usize << (first >> 6);
    let raw = bytes.get(..len)?;
    let mut value = u64::from(first & 0x3f);
    for b in &raw[1..] {
        value = (value << 8) | u64::from(*b);
    }
    Some((value, len))
}

/// RFC 9000 appendix A.3.
fn decode_packet_number(largest: Option<u64>, truncated: u64, bits: u32) -> u64 {
    let expected = largest.map_or(0, |l| l + 1);
    let window = 1u64 << bits;
    let half = window / 2;
    let candidate = (expected & !(window - 1)) | truncated;
    if candidate + half <= expected && candidate < (1u64 << 62) - window {
        candidate + window
    } else if candidate > expected + half && candidate >= window {
        candidate - window
    } else {
        candidate
    }
}

fn initial_keys(dcid: &[u8]) -> Option<(Keys, Keys)> {
    let suite = rustls::crypto::aws_lc_rs::cipher_suite::TLS13_AES_128_GCM_SHA256
        .tls13()?
        .quic_suite()?;
    Some((
        suite.keys(dcid, Side::Server, Version::V1),
        suite.keys(dcid, Side::Client, Version::V1),
    ))
}

fn inspect_datagram(state: &mut FlowState, from_client: bool, datagram: &[u8]) {
    let mut rest = datagram;
    while let Some(&first) = rest.first() {
        if first & 0x80 == 0 || rest.get(1..5) != Some(&[0, 0, 0, 1][..]) {
            // A short header (1-RTT), version negotiation or another version.
            return;
        }
        let Some(end) = long_packet(state, from_client, rest) else {
            return;
        };
        rest = &rest[end..];
    }
}

/// Handles one long-header packet; returns its length.
fn long_packet(state: &mut FlowState, from_client: bool, packet: &[u8]) -> Option<usize> {
    let first = packet[0];
    let mut p = 5;
    let dcid_len = *packet.get(p)? as usize;
    let dcid = packet.get(p + 1..p + 1 + dcid_len)?.to_vec();
    p += 1 + dcid_len;
    let scid_len = *packet.get(p)? as usize;
    let scid = packet.get(p + 1..p + 1 + scid_len)?.to_vec();
    p += 1 + scid_len;
    let kind = (first >> 4) & 0x03;
    if kind == 3 {
        // Retry: the client starts again with a new destination connection ID.
        state.dcid = None;
        state.keys = None;
        return Some(packet.len());
    }
    if kind == 0 {
        let (token_len, n) = varint(packet.get(p..)?)?;
        p += n + token_len as usize;
    }
    let (length, n) = varint(packet.get(p..)?)?;
    p += n;
    let end = p + length as usize;
    if end > packet.len() {
        return None;
    }
    match kind {
        0 => {
            if from_client && state.dcid.is_none() {
                state.keys = initial_keys(&dcid);
                state.known_cids.push(dcid.clone());
                state.dcid = Some(dcid);
            }
            if !state.known_cids.contains(&scid) {
                state.known_cids.push(scid);
            }
            if open_initial(state, from_client, &packet[..end], p).is_none() {
                state.flow.undecryptable_initial_packets += 1;
            }
        }
        1 => state.flow.zero_rtt_packets += 1,
        _ => {}
    }
    Some(end)
}

fn open_initial(
    state: &mut FlowState,
    from_client: bool,
    packet: &[u8],
    pn_offset: usize,
) -> Option<()> {
    let (as_server, as_client) = state.keys.as_ref()?;
    let keys = if from_client { as_server } else { as_client };
    let mut buf = packet.to_vec();
    let sample = buf
        .get(pn_offset + 4..pn_offset + 4 + keys.remote.header.sample_len())?
        .to_vec();
    {
        let (head, tail) = buf.split_at_mut(pn_offset);
        keys.remote
            .header
            .decrypt_in_place(&sample, &mut head[0], tail.get_mut(..4)?)
            .ok()?;
    }
    let pn_len = usize::from(buf[0] & 0x03) + 1;
    let truncated = buf[pn_offset..pn_offset + pn_len]
        .iter()
        .fold(0u64, |acc, b| (acc << 8) | u64::from(*b));
    let largest = if from_client {
        &mut state.client_largest
    } else {
        &mut state.server_largest
    };
    let pn = decode_packet_number(*largest, truncated, 8 * pn_len as u32);
    let (header, payload) = buf.split_at_mut(pn_offset + pn_len);
    let plain = keys
        .remote
        .packet
        .decrypt_in_place(pn, header, payload)
        .ok()?;
    *largest = Some(largest.map_or(pn, |l| l.max(pn)));

    let stream = if from_client {
        &mut state.client_stream
    } else {
        &mut state.server_stream
    };
    read_frames(plain, stream)?;
    while let Some((kind, body)) = stream.next_message() {
        match (from_client, kind) {
            (true, 1) => state.flow.client_hellos.extend(client_hello(&body)),
            (false, 2) => state.flow.server_hellos.extend(server_hello(&body)),
            _ => {}
        }
    }
    Some(())
}

fn read_frames(plain: &[u8], stream: &mut CryptoStream) -> Option<()> {
    let mut p = 0;
    let next = |p: &mut usize| -> Option<u64> {
        let (v, n) = varint(plain.get(*p..)?)?;
        *p += n;
        Some(v)
    };
    while p < plain.len() {
        match next(&mut p)? {
            0x00 | 0x01 => {}
            kind @ (0x02 | 0x03) => {
                next(&mut p)?;
                next(&mut p)?;
                let ranges = next(&mut p)?;
                next(&mut p)?;
                for _ in 0..ranges {
                    next(&mut p)?;
                    next(&mut p)?;
                }
                if kind == 0x03 {
                    for _ in 0..3 {
                        next(&mut p)?;
                    }
                }
            }
            0x06 => {
                let offset = next(&mut p)?;
                let len = next(&mut p)? as usize;
                stream.insert(offset, plain.get(p..p + len)?);
                p += len;
            }
            kind @ (0x1c | 0x1d) => {
                next(&mut p)?;
                if kind == 0x1c {
                    next(&mut p)?;
                }
                let len = next(&mut p)? as usize;
                p += len;
            }
            _ => return None,
        }
    }
    Some(())
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let (head, tail) = (self.0.get(..n)?, self.0.get(n..)?);
        self.0 = tail;
        Some(head)
    }

    fn u8(&mut self) -> Option<u8> {
        Some(self.take(1)?[0])
    }

    fn u16(&mut self) -> Option<u16> {
        let b = self.take(2)?;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    fn vec8(&mut self) -> Option<&'a [u8]> {
        let n = self.u8()? as usize;
        self.take(n)
    }

    fn vec16(&mut self) -> Option<&'a [u8]> {
        let n = self.u16()? as usize;
        self.take(n)
    }
}

fn u16s<T: From<u16>>(bytes: &[u8]) -> Vec<T> {
    let (pairs, _) = bytes.as_chunks::<2>();
    pairs
        .iter()
        .map(|pair| T::from(u16::from_be_bytes(*pair)))
        .collect()
}

fn extensions(bytes: &[u8]) -> Option<Vec<(u16, &[u8])>> {
    let mut r = Reader(bytes);
    let mut all = Vec::new();
    while !r.0.is_empty() {
        let kind = r.u16()?;
        all.push((kind, r.vec16()?));
    }
    Some(all)
}

fn client_hello(body: &[u8]) -> Option<ClientHello> {
    let mut r = Reader(body);
    r.take(2 + 32)?;
    r.vec8()?;
    let cipher_suites = u16s(r.vec16()?);
    r.vec8()?;
    let mut hello = ClientHello {
        cipher_suites,
        supported_versions: Vec::new(),
        supported_groups: Vec::new(),
        key_share_groups: Vec::new(),
        signature_schemes: Vec::new(),
        offers_psk: false,
        offers_early_data: false,
    };
    for (kind, data) in extensions(r.vec16()?)? {
        let mut d = Reader(data);
        match kind {
            0x000a => hello.supported_groups = u16s(d.vec16()?),
            0x000d => hello.signature_schemes = u16s(d.vec16()?),
            0x002b => hello.supported_versions = u16s(d.vec8()?),
            0x0033 => {
                let mut shares = Reader(d.vec16()?);
                while !shares.0.is_empty() {
                    hello.key_share_groups.push(NamedGroup::from(shares.u16()?));
                    shares.vec16()?;
                }
            }
            0x0029 => hello.offers_psk = true,
            0x002a => hello.offers_early_data = true,
            _ => {}
        }
    }
    Some(hello)
}

/// SHA-256("HelloRetryRequest"), the random value that marks a HelloRetryRequest.
const RETRY_RANDOM: [u8; 32] = [
    0xcf, 0x21, 0xad, 0x74, 0xe5, 0x9a, 0x61, 0x11, 0xbe, 0x1d, 0x8c, 0x02, 0x1e, 0x65, 0xb8, 0x91,
    0xc2, 0xa2, 0x11, 0x16, 0x7a, 0xbb, 0x8c, 0x5e, 0x07, 0x9e, 0x09, 0xe2, 0xc8, 0xa8, 0x33, 0x9c,
];

fn server_hello(body: &[u8]) -> Option<ServerHello> {
    let mut r = Reader(body);
    r.take(2)?;
    let retry_request = r.take(32)? == RETRY_RANDOM;
    r.vec8()?;
    let cipher_suite = CipherSuite::from(r.u16()?);
    r.u8()?;
    let mut hello = ServerHello {
        retry_request,
        cipher_suite,
        selected_version: None,
        key_share_group: None,
        psk_accepted: false,
    };
    for (kind, data) in extensions(r.vec16()?)? {
        let mut d = Reader(data);
        match kind {
            0x002b => hello.selected_version = Some(ProtocolVersion::from(d.u16()?)),
            0x0033 => hello.key_share_group = Some(NamedGroup::from(d.u16()?)),
            0x0029 => hello.psk_accepted = true,
            _ => {}
        }
    }
    Some(hello)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::policy::TransportPolicy;
    use crate::probe::tests::{mesh, serve};
    use crate::probe::{Offer, probe};
    use std::time::Duration;

    #[test]
    fn varints_and_packet_numbers() {
        // RFC 9000 appendix A.1 examples.
        assert_eq!(varint(&[0x25]), Some((37, 1)));
        assert_eq!(varint(&[0x7b, 0xbd]), Some((15293, 2)));
        assert_eq!(varint(&[0x9d, 0x7f, 0x3e, 0x7d]), Some((494878333, 4)));
        assert_eq!(varint(&[0x7b]), None);
        // RFC 9000 appendix A.3 example.
        assert_eq!(
            decode_packet_number(Some(0xa82f30ea), 0x9b32, 16),
            0xa82f9b32
        );
        assert_eq!(decode_packet_number(None, 0, 8), 0);
    }

    #[test]
    fn crypto_frames_reassemble_out_of_order() {
        let mut stream = CryptoStream::default();
        stream.insert(4, &[9, 9]);
        assert_eq!(stream.next_message(), None);
        stream.insert(0, &[1, 0, 0, 2]);
        assert_eq!(stream.next_message(), Some((1, vec![9, 9])));
        // A retransmitted overlap adds nothing.
        stream.insert(2, &[0, 2, 9, 9]);
        assert_eq!(stream.next_message(), None);
    }

    #[tokio::test]
    async fn reads_the_policy_handshake_through_the_tap() {
        let mesh = mesh();
        let policy = TransportPolicy::approved();
        let server = serve(
            policy
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
        );
        let tap = WireTap::start().await.unwrap();
        tap.set_upstream(server.addr);

        let offer = Offer::policy(
            &policy,
            Some(mesh.client.clone()),
            vec![mesh.ca.certificate()],
        );
        let report = probe(tap.addr(), "127.0.0.1", &offer, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(report.accepted(), "{report:?}");

        let flows = tap.flows();
        assert_eq!(flows.len(), 1, "{flows:?}");
        let flow = &flows[0];
        assert_eq!(flow.undecryptable_initial_packets, 0, "{flow:?}");
        let hello = &flow.client_hellos[0];
        assert_eq!(hello.supported_groups, [NamedGroup::X25519MLKEM768]);
        assert_eq!(hello.key_share_groups, [NamedGroup::X25519MLKEM768]);
        assert_eq!(hello.signature_schemes, [SignatureScheme::ML_DSA_65]);
        assert_eq!(hello.supported_versions, [ProtocolVersion::TLSv1_3]);
        assert!(!hello.offers_psk && !hello.offers_early_data);
        let reply = &flow.server_hellos[..];
        assert_eq!(reply.len(), 1, "{reply:?}");
        assert!(!reply[0].retry_request);
        assert_eq!(reply[0].key_share_group, Some(NamedGroup::X25519MLKEM768));
        assert_eq!(reply[0].selected_version, Some(ProtocolVersion::TLSv1_3));
        assert!(!reply[0].psk_accepted);
        assert_eq!(flow.zero_rtt_packets, 0);
    }

    #[tokio::test]
    async fn each_connection_from_one_address_is_its_own_flow() {
        let mesh = mesh();
        let policy = TransportPolicy::approved();
        let server = serve(
            policy
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
        );
        let tap = WireTap::start().await.unwrap();
        tap.set_upstream(server.addr);

        // One client endpoint (one source address), two connections.
        let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let config = policy
            .client_config(&mesh.client, &[mesh.ca.certificate()])
            .unwrap();
        for _ in 0..2 {
            let conn = endpoint
                .connect_with(config.clone(), tap.addr(), "127.0.0.1")
                .unwrap()
                .await
                .unwrap();
            conn.close(0u32.into(), b"done");
        }
        endpoint.wait_idle().await;

        let flows = tap.flows();
        assert_eq!(flows.len(), 2, "{flows:?}");
        for flow in &flows {
            assert_eq!(flow.undecryptable_initial_packets, 0, "{flow:?}");
            assert_eq!(flow.client_hellos.len(), 1, "{flow:?}");
            assert!(!flow.client_hellos[0].offers_psk, "no resumption: {flow:?}");
            assert_eq!(
                flow.server_hellos[0].key_share_group,
                Some(NamedGroup::X25519MLKEM768)
            );
        }
        assert_eq!(flows[0].client, flows[1].client);
    }

    /// A peer restarting behind the tap: while it is down, the tap's connected upstream socket
    /// gets ICMP port-unreachable errors, which surface on whichever of send or recv comes
    /// next. The session must survive both.
    #[tokio::test]
    async fn survives_the_upstream_peer_restarting() {
        let mesh = mesh();
        let policy = TransportPolicy::approved();
        let port = std::net::UdpSocket::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let upstream: SocketAddr = ([127, 0, 0, 1], port).into();
        let tap = WireTap::start().await.unwrap();
        tap.set_upstream(upstream);

        // One client endpoint, so both attempts share the tap session.
        let endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
        let config = policy
            .client_config(&mesh.client, &[mesh.ca.certificate()])
            .unwrap();
        let attempt = || {
            let connecting = endpoint
                .connect_with(config.clone(), tap.addr(), "127.0.0.1")
                .unwrap();
            tokio::time::timeout(Duration::from_secs(3), connecting)
        };
        // Nothing listens upstream yet.
        assert!(!matches!(attempt().await, Ok(Ok(_))));
        assert!(
            tap.flows().iter().any(|f| !f.relay_errors.is_empty()),
            "the downtime produced no socket errors: {:?}",
            tap.flows()
        );

        let server = quinn::Endpoint::server(
            policy
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
            upstream,
        )
        .unwrap();
        let accept = server.clone();
        tokio::spawn(async move {
            while let Some(incoming) = accept.accept().await {
                if let Ok(conn) = incoming.await {
                    conn.closed().await;
                }
            }
        });
        let conn = attempt()
            .await
            .expect("the tap still relays after the upstream came back")
            .unwrap();
        conn.close(0u32.into(), b"done");
    }

    #[tokio::test]
    async fn sees_the_retry_request_that_defeats_a_classical_first_offer() {
        let mesh = mesh();
        let policy = TransportPolicy::approved();
        let server = serve(
            policy
                .server_config(&mesh.server, &[mesh.ca.certificate()])
                .unwrap(),
        );
        let tap = WireTap::start().await.unwrap();
        tap.set_upstream(server.addr);

        let offer = Offer::policy(
            &policy,
            Some(mesh.client.clone()),
            vec![mesh.ca.certificate()],
        )
        .with_kx_groups(&[NamedGroup::X25519, NamedGroup::X25519MLKEM768]);
        let report = probe(tap.addr(), "127.0.0.1", &offer, Duration::from_secs(5))
            .await
            .unwrap();
        assert!(report.accepted(), "{report:?}");

        let flow = &tap.flows()[0];
        assert_eq!(flow.client_hellos.len(), 2, "{flow:?}");
        assert_eq!(flow.client_hellos[0].key_share_groups, [NamedGroup::X25519]);
        assert_eq!(
            flow.client_hellos[1].key_share_groups,
            [NamedGroup::X25519MLKEM768]
        );
        let replies: Vec<_> = flow
            .server_hellos
            .iter()
            .map(|h| (h.retry_request, h.key_share_group))
            .collect();
        assert_eq!(
            replies,
            [
                (true, Some(NamedGroup::X25519MLKEM768)),
                (false, Some(NamedGroup::X25519MLKEM768)),
            ]
        );
    }
}
