//! The UDP heartbeat adapter for player sync (ADR-0053).
//!
//! v1 transport: one multicast group on the loopback interface. Broadcast does not
//! deliver on the Linux loopback, multicast does, and the same mechanism scales to a LAN
//! later by joining the group on the LAN interface instead — the message format is
//! unchanged (ADR-0053 decision 2, transport wording amended at implementation). The
//! adapter owns all backend terms: sockets, the group address, and the mapping of the
//! sender's CLOCK_MONOTONIC timestamp onto the local [`Instant`] domain (on one machine
//! both are the same clock).
//!
//! Threads: one sender re-broadcasts the published own state at the heartbeat cadence,
//! one receiver decodes heartbeats, emits `SyncPeerUpdated` per heartbeat and
//! `SyncPeerLost` after three missed ones. Dropping the adapter stops both (ADR-0005).

mod codec;

pub use codec::{Heartbeat, MESSAGE_LEN, WireTransport, decode, encode};

use std::collections::HashMap;
use std::io;
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use sb_core::{AdapterEvent, EventSink, OwnSyncState, PeerTransport, SyncPeer, SyncPeers};

/// The default heartbeat port (ADR-0053).
pub const DEFAULT_PORT: u16 = 47873;
/// The multicast group; v1 joins it on the loopback interface only.
const GROUP: &str = "239.255.42.99";
/// The heartbeat cadence (ADR-0053).
const HEARTBEAT_EVERY: Duration = Duration::from_millis(100);
/// A peer is lost after three missed heartbeats (ADR-0053).
const PEER_TIMEOUT: Duration = Duration::from_millis(300);
/// Send errors are reported at most this often, so a down interface does not flood.
const ERROR_EVERY: Duration = Duration::from_secs(5);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

struct Shared {
    name: String,
    follows: Option<[u8; 16]>,
    own: Option<OwnSyncState>,
    /// CLOCK_MONOTONIC micros corresponding to the published state's `at` (the phase
    /// sample time), computed at publish so the wire carries the sample time, not the
    /// send time (ADR-0053).
    own_sample_micros: u64,
}

/// The multicast heartbeat adapter (ADR-0053). Construct with [`UdpSyncPeers::new`]; on
/// socket failure it runs degraded — one `SyncError` event, then no-ops — so the
/// composition root always has a port to inject.
pub struct UdpSyncPeers {
    id_hex: String,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    threads: Mutex<Vec<JoinHandle<()>>>,
}

impl UdpSyncPeers {
    /// Binds the default-identity adapter on `port`: a random peer id and the hostname as
    /// the display name.
    pub fn new(sink: EventSink, port: u16) -> Self {
        Self::with_identity(sink, port, random_id(), default_name())
    }

    /// Binds the adapter with an explicit identity (tests).
    pub fn with_identity(sink: EventSink, port: u16, id: [u8; 16], name: String) -> Self {
        let id_hex = hex(&id);
        let shared = Arc::new(Mutex::new(Shared {
            name,
            follows: None,
            own: None,
            own_sample_micros: 0,
        }));
        let stop = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::new();
        match bind_socket(port) {
            Ok(socket) => {
                let socket = Arc::new(socket);
                threads.push(spawn_send(
                    socket.clone(),
                    shared.clone(),
                    stop.clone(),
                    id,
                    sink.clone(),
                    port,
                ));
                threads.push(spawn_recv(socket, stop.clone(), id, sink.clone()));
            }
            Err(e) => {
                sink.emit(AdapterEvent::SyncError {
                    message: format!("sync unavailable: {e}"),
                });
            }
        }
        Self {
            id_hex,
            shared,
            stop,
            threads: Mutex::new(threads),
        }
    }
}

impl Drop for UdpSyncPeers {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for handle in lock(&self.threads).drain(..) {
            let _ = handle.join();
        }
    }
}

impl SyncPeers for UdpSyncPeers {
    fn own_id(&self) -> String {
        self.id_hex.clone()
    }

    fn own_name(&self) -> String {
        lock(&self.shared).name.clone()
    }

    fn set_name(&mut self, name: &str) {
        lock(&self.shared).name = name.to_owned();
    }

    fn follow(&mut self, peer: Option<&str>) {
        lock(&self.shared).follows = peer.and_then(unhex);
    }

    fn publish(&mut self, own: OwnSyncState) {
        // Map the app's sample time onto the wire clock: both are CLOCK_MONOTONIC on
        // one machine, so subtracting the age from now gives the sample's micros.
        let age = Instant::now().saturating_duration_since(own.at);
        let mut shared = lock(&self.shared);
        shared.own_sample_micros = monotonic_micros().saturating_sub(age.as_micros() as u64);
        shared.own = Some(own);
    }
}

fn spawn_send(
    socket: Arc<UdpSocket>,
    shared: Arc<Mutex<Shared>>,
    stop: Arc<AtomicBool>,
    id: [u8; 16],
    sink: EventSink,
    port: u16,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let dest: std::net::SocketAddr = format!("{GROUP}:{port}").parse().expect("numeric group");
        let mut last_error: Option<Instant> = None;
        while !stop.load(Ordering::SeqCst) {
            let hb = {
                let shared = lock(&shared);
                let own = shared.own.clone();
                Heartbeat {
                    id,
                    name: shared.name.clone(),
                    follows: shared.follows,
                    // The phase sample time, preserved across re-broadcasts; fresh only
                    // while nothing has been published yet (Empty transport, phase 0).
                    sample_time_micros: if own.is_some() {
                        shared.own_sample_micros
                    } else {
                        monotonic_micros()
                    },
                    phase: own.as_ref().map_or(0.0, |o| o.phase),
                    bpm: own.as_ref().and_then(|o| o.bpm).unwrap_or(f32::NAN),
                    output_latency_micros: own
                        .as_ref()
                        .map_or(0, |o| o.output_latency.as_micros() as u64),
                    transport: own
                        .as_ref()
                        .map_or(WireTransport::Empty, |o| wire_transport(o.transport)),
                }
            };
            if let Err(e) = socket.send_to(&encode(&hb), dest) {
                let now = Instant::now();
                if last_error.is_none_or(|t| now.duration_since(t) > ERROR_EVERY) {
                    last_error = Some(now);
                    sink.emit(AdapterEvent::SyncError {
                        message: format!("sync send failed: {e}"),
                    });
                }
            }
            thread::sleep(HEARTBEAT_EVERY);
        }
    })
}

fn spawn_recv(
    socket: Arc<UdpSocket>,
    stop: Arc<AtomicBool>,
    own_id: [u8; 16],
    sink: EventSink,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let _ = socket.set_read_timeout(Some(Duration::from_millis(50)));
        let mut peers: HashMap<[u8; 16], (Instant, SyncPeer)> = HashMap::new();
        let mut buf = [0u8; MESSAGE_LEN];
        while !stop.load(Ordering::SeqCst) {
            match socket.recv_from(&mut buf) {
                Ok((n, _)) => {
                    let Some(hb) = decode(&buf[..n]) else {
                        continue;
                    };
                    if hb.id == own_id {
                        continue;
                    }
                    // Map the sender's monotonic sample time onto the local Instant
                    // domain; on one machine both are CLOCK_MONOTONIC. Cap the age so a
                    // skewed sender cannot push the phase arbitrarily far into the past.
                    let age = monotonic_micros()
                        .saturating_sub(hb.sample_time_micros)
                        .min(1_000_000);
                    let at = Instant::now() - Duration::from_micros(age);
                    let peer = SyncPeer {
                        id: hex(&hb.id),
                        name: hb.name,
                        bpm: (!hb.bpm.is_nan()).then_some(hb.bpm),
                        phase: hb.phase,
                        at,
                        transport: peer_transport(hb.transport),
                        output_latency: Duration::from_micros(hb.output_latency_micros),
                        follows: hb.follows.map(|f| hex(&f)),
                    };
                    peers.insert(hb.id, (Instant::now(), peer.clone()));
                    sink.emit(AdapterEvent::SyncPeerUpdated { peer });
                }
                Err(e)
                    if e.kind() == io::ErrorKind::WouldBlock
                        || e.kind() == io::ErrorKind::TimedOut => {}
                Err(e) => log::warn!("sync recv failed: {e}"),
            }
            let now = Instant::now();
            let lost: Vec<[u8; 16]> = peers
                .iter()
                .filter(|(_, (seen, _))| now.duration_since(*seen) > PEER_TIMEOUT)
                .map(|(id, _)| *id)
                .collect();
            for id in lost {
                peers.remove(&id);
                sink.emit(AdapterEvent::SyncPeerLost { id: hex(&id) });
            }
        }
    })
}

fn wire_transport(transport: PeerTransport) -> WireTransport {
    match transport {
        PeerTransport::Empty => WireTransport::Empty,
        PeerTransport::Paused => WireTransport::Paused,
        PeerTransport::Playing => WireTransport::Playing,
        PeerTransport::Ended => WireTransport::Ended,
    }
}

fn peer_transport(transport: WireTransport) -> PeerTransport {
    match transport {
        WireTransport::Empty => PeerTransport::Empty,
        WireTransport::Paused => PeerTransport::Paused,
        WireTransport::Playing => PeerTransport::Playing,
        WireTransport::Ended => PeerTransport::Ended,
    }
}

fn hex(bytes: &[u8; 16]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 16]> {
    if s.len() != 32 {
        return None;
    }
    let mut out = [0u8; 16];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

fn random_id() -> [u8; 16] {
    let mut id = [0u8; 16];
    let filled = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut id))
        .is_ok();
    if !filled {
        // Fallback: time and pid mixed in, so two instances still differ.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64);
        id[..8].copy_from_slice(&nanos.to_le_bytes());
        id[8..12].copy_from_slice(&std::process::id().to_le_bytes());
    }
    id
}

fn default_name() -> String {
    // Safety: gethostname writes at most `buf.len()` bytes into a valid buffer.
    unsafe {
        let mut buf = [0u8; 256];
        if libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) == 0 {
            let len = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            let name = String::from_utf8_lossy(&buf[..len]).into_owned();
            if !name.is_empty() {
                return name;
            }
        }
    }
    "player".to_owned()
}

fn monotonic_micros() -> u64 {
    // Safety: clock_gettime writes into a valid timespec.
    unsafe {
        let mut ts: libc::timespec = std::mem::zeroed();
        libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts);
        ts.tv_sec as u64 * 1_000_000 + ts.tv_nsec as u64 / 1_000
    }
}

/// An IPv4 address from its octets, in the memory layout `in_addr` expects.
fn ipv4(octets: [u8; 4]) -> libc::in_addr {
    libc::in_addr {
        s_addr: u32::from_ne_bytes(octets),
    }
}

/// Binds the multicast socket: SO_REUSEADDR so several instances share the port, membership
/// of the heartbeat group on the loopback interface only (v1 is loopback-only), and the
/// loopback interface for sending. std exposes none of these, hence libc.
fn bind_socket(port: u16) -> io::Result<UdpSocket> {
    use std::os::unix::io::FromRawFd;

    // Safety: every call operates on the fresh fd or valid static buffers; the fd is
    // wrapped into a UdpSocket exactly once on success and closed on every error path.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fail = |e: io::Error| {
            libc::close(fd);
            e
        };
        let one: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &one as *const _ as *const libc::c_void,
            size_of::<libc::c_int>() as libc::socklen_t,
        ) != 0
        {
            return Err(fail(io::Error::last_os_error()));
        }
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: port.to_be(),
            sin_addr: ipv4([0, 0, 0, 0]),
            sin_zero: [0; 8],
        };
        if libc::bind(
            fd,
            &addr as *const _ as *const libc::sockaddr,
            size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) != 0
        {
            return Err(fail(io::Error::last_os_error()));
        }
        let mreq = libc::ip_mreq {
            imr_multiaddr: ipv4([239, 255, 42, 99]),
            imr_interface: ipv4([127, 0, 0, 1]),
        };
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_ADD_MEMBERSHIP,
            &mreq as *const _ as *const libc::c_void,
            size_of::<libc::ip_mreq>() as libc::socklen_t,
        ) != 0
        {
            return Err(fail(io::Error::last_os_error()));
        }
        let ifaddr = ipv4([127, 0, 0, 1]);
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            &ifaddr as *const _ as *const libc::c_void,
            size_of::<libc::in_addr>() as libc::socklen_t,
        ) != 0
        {
            return Err(fail(io::Error::last_os_error()));
        }
        Ok(UdpSocket::from_raw_fd(fd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sb_core::event_channel;

    fn free_port() -> u16 {
        std::net::UdpSocket::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    fn own(bpm: f32, phase: f32) -> OwnSyncState {
        OwnSyncState {
            bpm: Some(bpm),
            phase,
            at: Instant::now(),
            transport: PeerTransport::Playing,
            output_latency: Duration::ZERO,
        }
    }

    #[test]
    fn hex_round_trip() {
        let id = [0xabu8; 16];
        assert_eq!(unhex(&hex(&id)), Some(id));
        assert_eq!(unhex("xyz"), None);
        assert_eq!(unhex("abcd"), None);
    }

    #[test]
    fn two_instances_discover_each_other_and_report_loss() {
        let port = free_port();
        let (sink_a, queue_a, _wake_a) = event_channel();
        let (sink_b, queue_b, _wake_b) = event_channel();
        let id_a = [1u8; 16];
        let id_b = [2u8; 16];
        let mut a = UdpSyncPeers::with_identity(sink_a, port, id_a, "alpha".to_owned());
        let _b = UdpSyncPeers::with_identity(sink_b, port, id_b, "beta".to_owned());

        a.publish(own(120.0, 0.25));

        // B sees A's heartbeat with the published state (heartbeats sent before the
        // publish carry no tempo, so wait for the published values).
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut seen = None;
        while Instant::now() < deadline {
            if let Some(AdapterEvent::SyncPeerUpdated { peer }) =
                queue_b.recv_timeout(Duration::from_millis(200))
                && peer.id == hex(&id_a)
                && peer.bpm == Some(120.0)
                && peer.phase == 0.25
            {
                seen = Some(peer);
                break;
            }
        }
        let peer = seen.expect("B should discover A");
        assert_eq!(peer.name, "alpha");
        assert_eq!(peer.bpm, Some(120.0));
        assert_eq!(peer.phase, 0.25);
        assert_eq!(peer.transport, PeerTransport::Playing);

        // A never reports its own id back to itself.
        let own = queue_a
            .recv_timeout(Duration::from_millis(400))
            .map(|e| match e {
                AdapterEvent::SyncPeerUpdated { peer } => peer.id,
                other => panic!("unexpected {other:?}"),
            });
        assert_ne!(own.as_deref(), Some(hex(&id_a).as_str()));

        // Dropping A loses it at B after the peer timeout.
        drop(a);
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut lost = false;
        while Instant::now() < deadline {
            if let Some(AdapterEvent::SyncPeerLost { id }) =
                queue_b.recv_timeout(Duration::from_millis(200))
                && id == hex(&id_a)
            {
                lost = true;
                break;
            }
        }
        assert!(lost, "B should report A lost after the timeout");
    }

    #[test]
    fn identity_getters_and_name_set() {
        let port = free_port();
        let (sink, _queue, _wake) = event_channel();
        let mut a = UdpSyncPeers::with_identity(sink, port, [3u8; 16], "gamma".to_owned());
        assert_eq!(a.own_id(), hex(&[3u8; 16]));
        assert_eq!(a.own_name(), "gamma");
        a.set_name("renamed");
        assert_eq!(a.own_name(), "renamed");
    }
}

#[cfg(test)]
mod sample_time_tests {
    use super::*;
    use sb_core::event_channel;

    fn free_port() -> u16 {
        std::net::UdpSocket::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    /// Regression: the wire must carry the phase SAMPLE time, not the send time — the
    /// adapter re-broadcasts the last published state, so stamping the send time makes
    /// the receiver extrapolate from the wrong anchor and the phase sawtooths at the
    /// heartbeat cadence.
    #[test]
    fn the_heartbeat_carries_the_phase_sample_time_not_the_send_time() {
        let port = free_port();
        let (sink_a, _queue_a, _wake_a) = event_channel();
        let (sink_b, queue_b, _wake_b) = event_channel();
        let mut a = UdpSyncPeers::with_identity(sink_a, port, [1u8; 16], "alpha".to_owned());
        let _b = UdpSyncPeers::with_identity(sink_b, port, [2u8; 16], "beta".to_owned());

        // Publish a state sampled half a second in the past.
        let own = OwnSyncState {
            bpm: Some(120.0),
            phase: 0.25,
            at: Instant::now() - Duration::from_millis(500),
            transport: PeerTransport::Playing,
            output_latency: Duration::ZERO,
        };
        a.publish(own);

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(AdapterEvent::SyncPeerUpdated { peer }) =
                queue_b.recv_timeout(Duration::from_millis(200))
                && peer.id == hex(&[1u8; 16])
                && peer.bpm == Some(120.0)
            {
                let age = Instant::now().saturating_duration_since(peer.at);
                assert!(
                    age >= Duration::from_millis(400),
                    "sample time preserved (age {age:?}), not restamped at send"
                );
                assert!(
                    age <= Duration::from_millis(2_000),
                    "sample time not arbitrarily old (age {age:?})"
                );
                return;
            }
        }
        panic!("no heartbeat with the published state arrived");
    }
}
