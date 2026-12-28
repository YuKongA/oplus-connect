//! SDP (Service Discovery Protocol) announce sender.
//!
//! Packet shape is an HTTP/1.1-style message carried over UDP and parsed by the
//! phone's `libcpkit.so` (`discovery::sdp::lan`, method table
//! `ANNOUNCE/QUERY/GOODBYE/SENSELESS/SENSELESS-ACK/SERVICE-PUBLISH/SERVICE-QUERY/SERVICE-ACK`).
//!
//! Verified on a ColorOS 17 tablet (OPPO Pad Mini, PDID 20108139A722): the exact
//! packet below makes the phone's PTC discovery scheduler register
//!
//! ```text
//! DisplayDevice(dvd=0F0B, deviceType=PC, deviceState=DISCOVERED,
//!               socketPort=10150, deviceIp=192.168.2.207,
//!               discoveryStrategy=lan, accountDigest=456564)
//! ```
//!
//! and the device shows up in the tablet's "附近的设备" list.
//!
//! ```text
//! ANNOUNCE / HTTP/1.1
//! MAN: "sdp/1"          <- protocol_name "sdp", protocol_version u16 == 1
//! NS: sdp/announce      <- namespace (must stay a plain namespace: "scp.device"
//!                          makes the generic discovery log
//!                          "Invalid service id format")
//! DSP: 1
//! CSP: 10150            <- TCP port the phone dials back on (DisplayDevice.socketPort)
//! DMS: 1
//! PDID: <hex>           <- protocol device id
//! AD: <short hex>       <- account digest; any value works for a fresh pairing
//! DT: 6                 <- device type (6 = PC)
//! DN: <string>          <- display name
//! ```
//!
//! SDP datagrams use source port 10151 and target `255.255.255.250:10150`, each private interface's directed broadcast, and a known peer's unicast address.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{debug, info, warn};

pub const SDP_ANNOUNCE_PORT: u16 = 10150;
pub const SDP_SOURCE_PORT: u16 = 10151;
pub const SDP_MULTICAST: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
/// SSDP-style broadcast address the official daemon publishes to.
pub const SDP_BROADCAST: Ipv4Addr = Ipv4Addr::new(255, 255, 255, 250);
/// LAN multicast port used by the OPPO `SENSELESS` presence/auto-connect packets.
pub const SENSELESS_PORT: u16 = 14544;

/// Interval between active LAN SDP `QUERY` probes.
const DISCOVERY_QUERY_INTERVAL: Duration = Duration::from_secs(8);
/// Minimum spacing between manually triggered discovery bursts.
const DISCOVERY_MANUAL_COOLDOWN: Duration = Duration::from_secs(1);
/// A discovered peer expires after missing ~3 consecutive query cycles.
const DISCOVERY_TTL_SECS: u64 = 25;

/// Device type enum values observed on the phone side.
pub const DEVICE_TYPE_PC: u16 = 6;

/// Builds the native Windows-style SDP announce used both for UDP responses
/// and for the phone's TCP `QUERY * HTTP/1.1` probe. `VIRTUAL_IP` is the address
/// the phone should dial, so it must be the local address on the link that
/// reaches that phone, not an arbitrary interface.
pub fn announce_payload_for(connect_port: u16, virtual_ip: &str) -> String {
    let pdid = crate::net_utils::pdid();
    let display_name = std::env::var("OPLUS_DN").unwrap_or_else(|_| crate::net_utils::hostname());
    let account_digest = std::env::var("OPLUS_AD").unwrap_or_else(|_| "456564".to_string());
    format!(
        concat!(
            "ANNOUNCE * HTTP/1.1\r\n",
            "MAN: \"sdp/1\"\r\n",
            "NS: scp.device\r\n",
            "DSP: 10151\r\n",
            "CSP: {port}\r\n",
            "DMS: 0\r\n",
            "PDID: {pdid}\r\n",
            "AD: {ad}\r\n",
            "DT: {dt}\r\n",
            "DN: {name}\r\n",
            "VIRTUAL_IP: {virtual_ip}\r\n",
            "NSDATA: \r\n",
            "\r\n"
        ),
        port = connect_port,
        pdid = pdid.to_uppercase(),
        ad = account_digest,
        dt = DEVICE_TYPE_PC,
        name = display_name,
        virtual_ip = virtual_ip,
    )
}

/// Convenience wrapper for callers that do not know the peer link yet.
pub fn announce_payload(connect_port: u16) -> String {
    let virtual_ip = std::env::var("OPLUS_VIRTUAL_IP")
        .ok()
        .filter(|value| !value.is_empty())
        .or_else(|| crate::net_utils::local_ip_for(None))
        .unwrap_or_else(|| "127.0.0.1".to_string());
    announce_payload_for(connect_port, &virtual_ip)
}

pub struct Announcer {
    socket: UdpSocket,
    query_socket: UdpSocket,
    discover_socket: UdpSocket,
    pdid: String,
    display_name: String,
    connect_port: u16,
    account_digest: String,
    official_sdp: bool,
    virtual_ip: String,
    private_broadcasts: Vec<Ipv4Addr>,
}

/// Owns the blocking UDP worker. Dropping this handle requests cancellation;
/// shutdown additionally waits until both discovery sockets have been released.
#[must_use = "the announcer stops when its task handle is dropped"]
pub struct AnnouncerTask {
    cancelled: Arc<AtomicBool>,
    worker: Option<tokio::task::JoinHandle<()>>,
}

impl AnnouncerTask {
    pub async fn shutdown(mut self) -> Result<(), tokio::task::JoinError> {
        self.cancelled.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            worker.await?;
        }
        Ok(())
    }
}

impl Drop for AnnouncerTask {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
    }
}

impl Announcer {
    pub fn new(connect_port: u16) -> std::io::Result<Self> {
        // The receiver uses source port 10151 to recognize the official SDP
        // announcement. An ephemeral-port fallback looks successful but is ignored.
        let socket = UdpSocket::bind(("0.0.0.0", SDP_SOURCE_PORT))?;
        socket.set_broadcast(true)?;
        socket.set_write_timeout(Some(Duration::from_millis(500)))?;
        socket.set_nonblocking(true)?;

        // Dedicated ephemeral UDP socket for active LAN SDP `QUERY` probes and
        // receiving unicast `ANNOUNCE` replies without colliding with 10151.
        let discover_socket = UdpSocket::bind(("0.0.0.0", 0))?;
        discover_socket.set_broadcast(true)?;
        let _ = discover_socket.set_multicast_loop_v4(false);
        discover_socket.set_write_timeout(Some(Duration::from_millis(500)))?;
        discover_socket.set_nonblocking(true)?;

        // PLZ110 sends a multicast QUERY and only processes the unicast
        // ANNOUNCE response. Unsolicited announcements are rejected by its
        // generic discovery dispatcher.
        let query_socket = UdpSocket::bind(("0.0.0.0", SDP_ANNOUNCE_PORT))?;
        let _ = query_socket.join_multicast_v4(&SDP_MULTICAST, &Ipv4Addr::UNSPECIFIED);
        for iface_ip in crate::net_utils::private_interface_ips() {
            let _ = query_socket.join_multicast_v4(&SDP_MULTICAST, &iface_ip);
        }
        query_socket.set_read_timeout(Some(Duration::from_millis(100)))?;

        // Overridable so each protocol experiment can present a fresh identity
        // (the phone caches peers by PDID and would otherwise skip re-dialling).
        let pdid = crate::net_utils::pdid();
        let display_name =
            std::env::var("OPLUS_DN").unwrap_or_else(|_| crate::net_utils::hostname());
        let private_broadcasts = crate::net_utils::private_broadcast_ips();

        // Short digest, matching the shape observed from the official daemon
        // (`AD: 456564` / phone's `AD: 989A18`).
        let account_digest = std::env::var("OPLUS_AD").unwrap_or_else(|_| "456564".to_string());
        // The phone's own QUERY→ANNOUNCE path expects the native `scp.device`
        // announcement; `OPLUS_SDP_LEGACY=1` falls back to the old namespace.
        let official_sdp = std::env::var("OPLUS_SDP_LEGACY").as_deref() != Ok("1");
        let virtual_ip = std::env::var("OPLUS_VIRTUAL_IP")
            .ok()
            .filter(|value| !value.is_empty())
            .or_else(|| crate::net_utils::local_ip_for(None))
            .unwrap_or_else(|| "127.0.0.1".to_string());

        Ok(Self {
            socket,
            query_socket,
            discover_socket,
            pdid,
            display_name,
            connect_port,
            private_broadcasts,
            account_digest,
            official_sdp,
            virtual_ip,
        })
    }

    pub fn payload(&self) -> String {
        self.payload_with(&self.virtual_ip)
    }

    pub fn payload_with(&self, virtual_ip: &str) -> String {
        if self.official_sdp {
            // PLZ110 rejects the old tablet namespace as an unsupported LAN
            // packet. This is the native Windows scp.device announcement.
            return format!(
                concat!(
                    "ANNOUNCE * HTTP/1.1\r\n",
                    "MAN: \"sdp/1\"\r\n",
                    "NS: scp.device\r\n",
                    "DSP: 10151\r\n",
                    "CSP: {port}\r\n",
                    "DMS: 0\r\n",
                    "PDID: {pdid}\r\n",
                    "AD: {ad}\r\n",
                    "DT: {dt}\r\n",
                    "DN: {name}\r\n",
                    "VIRTUAL_IP: {virtual_ip}\r\n",
                    "NSDATA: \r\n",
                    "\r\n"
                ),
                port = self.connect_port,
                pdid = self.pdid.to_uppercase(),
                ad = self.account_digest,
                dt = DEVICE_TYPE_PC,
                name = self.display_name,
                virtual_ip = virtual_ip,
            );
        }

        // Byte-identical to the packet the tablet accepted (see module docs).
        format!(
            concat!(
                "ANNOUNCE / HTTP/1.1\r\n",
                "MAN: \"sdp/1\"\r\n",
                "NS: sdp/announce\r\n",
                "DSP: 1\r\n",
                "CSP: {port}\r\n",
                "DMS: 1\r\n",
                "PDID: {pdid}\r\n",
                "AD: {ad}\r\n",
                "DT: {dt}\r\n",
                "DN: {name}\r\n",
                "\r\n"
            ),
            port = self.connect_port,
            pdid = self.pdid,
            ad = self.account_digest,
            dt = DEVICE_TYPE_PC,
            name = self.display_name,
        )
    }

    /// Builds the `SENSELESS` presence packet the official daemon multicasts to
    /// 239.255.255.250:14544 every 5 s; ColorOS phones use it to auto-connect.
    pub fn senseless_payload(&self, virtual_ip: &str) -> String {
        format!(
            concat!(
                "SENSELESS * HTTP/1.1\r\n",
                "MAN: \"sdp/1\"\r\n",
                "NS: scp.device\r\n",
                "DSP: 10151\r\n",
                "CSP: {csp}\r\n",
                "DMS: 0\r\n",
                "PDID: {pdid}\r\n",
                "AD: {ad}\r\n",
                "DT: 11\r\n",
                "DN: {name}\r\n",
                "VIRTUAL_IP: {virtual_ip}\r\n",
                "\r\n"
            ),
            csp = self.connect_port,
            pdid = self.pdid.to_uppercase(),
            ad = self.account_digest.to_lowercase(),
            name = self.display_name,
            virtual_ip = virtual_ip,
        )
    }

    fn senseless_once(&self, interfaces: &[crate::net_utils::PrivateIpv4Interface]) {
        if interfaces.is_empty() {
            let payload = self.senseless_payload(&self.virtual_ip);
            let target = SocketAddr::from((SDP_MULTICAST, SENSELESS_PORT));
            if let Err(error) = self.socket.send_to(payload.as_bytes(), target) {
                debug!("senseless multicast {} failed: {}", target, error);
            }
            return;
        }
        for iface in interfaces {
            let payload = self.senseless_payload(&iface.addr.to_string());
            if set_multicast_if_v4(&self.socket, iface.addr).is_ok() {
                let target = SocketAddr::from((SDP_MULTICAST, SENSELESS_PORT));
                if let Err(error) = self.socket.send_to(payload.as_bytes(), target) {
                    debug!("senseless multicast via {} failed: {}", iface.addr, error);
                }
            }
        }
    }

    /// Builds an active SDP `QUERY` packet carrying full PC identity headers.
    /// Verified against ColorOS phones: minimal `MAN`/`NS`-only queries are
    /// ignored, whereas full identity headers elicit an immediate `ANNOUNCE`.
    pub fn query_payload_with(&self, virtual_ip: &str, response_port: u16) -> String {
        format!(
            concat!(
                "QUERY * HTTP/1.1\r\n",
                "MAN: \"sdp/1\"\r\n",
                "NS: scp.device\r\n",
                "DSP: {dsp}\r\n",
                "CSP: {port}\r\n",
                "DMS: 0\r\n",
                "PDID: {pdid}\r\n",
                "AD: {ad}\r\n",
                "DT: {dt}\r\n",
                "DN: {name}\r\n",
                "VIRTUAL_IP: {virtual_ip}\r\n",
                "\r\n"
            ),
            dsp = response_port,
            port = self.connect_port,
            pdid = self.pdid.to_uppercase(),
            ad = self.account_digest,
            dt = DEVICE_TYPE_PC,
            name = self.display_name,
            virtual_ip = virtual_ip,
        )
    }

    /// Sends an active SDP `QUERY` out every private IPv4 interface via both
    /// per-interface multicast (`239.255.255.250:10150`) and directed subnet
    /// broadcast so multi-homed hosts reach phones on Wi-Fi / LAN subnets.
    pub fn query_once(&self) {
        let interfaces = crate::net_utils::private_ipv4_interfaces();
        self.query_once_on(&interfaces);
    }

    fn query_once_on(&self, interfaces: &[crate::net_utils::PrivateIpv4Interface]) {
        let response_port = self
            .discover_socket
            .local_addr()
            .map(|addr| addr.port())
            .unwrap_or(SDP_SOURCE_PORT);
        if interfaces.is_empty() {
            let payload = self.query_payload_with(&self.virtual_ip, response_port);
            let _ = self
                .discover_socket
                .send_to(payload.as_bytes(), (SDP_MULTICAST, SDP_ANNOUNCE_PORT));
            return;
        }
        for iface in interfaces {
            let payload = self.query_payload_with(&iface.addr.to_string(), response_port);
            if set_multicast_if_v4(&self.discover_socket, iface.addr).is_ok() {
                let target = SocketAddr::from((SDP_MULTICAST, SDP_ANNOUNCE_PORT));
                if let Err(error) = self.discover_socket.send_to(payload.as_bytes(), target) {
                    debug!("sdp query multicast via {} failed: {}", iface.addr, error);
                }
            }
            if let Some(brd) = iface.broadcast {
                let target = SocketAddr::from((brd, SDP_ANNOUNCE_PORT));
                if let Err(error) = self.discover_socket.send_to(payload.as_bytes(), target) {
                    debug!("sdp query directed broadcast {} failed: {}", target, error);
                }
            }
        }
    }

    /// Publishes via SSDP, every detected private subnet, and a known peer.
    /// Each target carries the local address of the link it leaves from, so the
    /// phone dials an address it can actually reach on a multi-homed host.
    pub fn announce_once(&self, peer: Option<Ipv4Addr>) {
        let default = self.payload();
        let directed: Vec<(Ipv4Addr, String)> = self
            .private_broadcasts
            .iter()
            .map(|ip| {
                let virtual_ip = crate::net_utils::local_ip_for(Some(&ip.to_string()))
                    .unwrap_or_else(|| self.virtual_ip.clone());
                (*ip, self.payload_with(&virtual_ip))
            })
            .collect();
        let unicast = peer.map(|ip| {
            let virtual_ip = crate::net_utils::local_ip_for(Some(&ip.to_string()))
                .unwrap_or_else(|| self.virtual_ip.clone());
            (ip, self.payload_with(&virtual_ip))
        });

        for port in [SDP_ANNOUNCE_PORT, SDP_SOURCE_PORT] {
            let bcast = SocketAddr::from((SDP_BROADCAST, port));
            if let Err(e) = self.socket.send_to(default.as_bytes(), bcast) {
                debug!("sdp announce broadcast {} failed: {}", bcast, e);
            }
            for (ip, payload) in &directed {
                let target = SocketAddr::from((*ip, port));
                if let Err(e) = self.socket.send_to(payload.as_bytes(), target) {
                    debug!("sdp directed broadcast {} failed: {}", target, e);
                }
            }
            if let Some((ip, payload)) = &unicast {
                let target = SocketAddr::from((*ip, port));
                if let Err(e) = self.socket.send_to(payload.as_bytes(), target) {
                    debug!("sdp announce unicast {} failed: {}", target, e);
                }
            }
        }
    }

    pub fn spawn(
        self,
        peer_provider: impl Fn() -> Option<Ipv4Addr> + Send + 'static,
    ) -> AnnouncerTask {
        self.spawn_inner(None, peer_provider)
    }

    pub fn spawn_with_state(
        self,
        state: crate::state::AppState,
        peer_provider: impl Fn() -> Option<Ipv4Addr> + Send + 'static,
    ) -> AnnouncerTask {
        self.spawn_inner(Some(state), peer_provider)
    }

    fn spawn_inner(
        self,
        state: Option<crate::state::AppState>,
        peer_provider: impl Fn() -> Option<Ipv4Addr> + Send + 'static,
    ) -> AnnouncerTask {
        let cancelled = Arc::new(AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let worker = tokio::task::spawn_blocking(move || {
            info!("sdp announcer started (DT=PC, CSP={})", self.connect_port);
            debug!("sdp announce payload: {:?}", self.payload());
            let mut last_announce: Option<Instant> = None;
            let mut last_senseless: Option<Instant> = None;
            let mut last_query: Option<Instant> = None;
            let mut last_prune = Instant::now();
            let discover_port = self
                .discover_socket
                .local_addr()
                .map(|addr| addr.port())
                .ok();
            let mut local_ips = crate::net_utils::private_interface_ips();
            let mut recv_buf = [0u8; 2048];
            while !worker_cancelled.load(Ordering::Acquire) {
                match self.query_socket.recv_from(&mut recv_buf) {
                    Ok((size, source)) => {
                        let packet = &recv_buf[..size];
                        if packet.starts_with(b"QUERY ")
                            && packet
                                .windows(b"NS: scp.device".len())
                                .any(|part| part == b"NS: scp.device")
                        {
                            // Directed subnet broadcasts loop back to our own
                            // 10150 listener; ignore our active discovery socket.
                            let self_query = discover_port == Some(source.port())
                                && is_local_ip(source.ip(), &local_ips);
                            if !self_query {
                                debug!("sdp query from {}", source);
                                if let SocketAddr::V4(v4) = source {
                                    crate::net_utils::remember_lan_peer(*v4.ip());
                                }
                                // The reply must leave from the official source port
                                // 10151; an ephemeral port is ignored by the phone.
                                let virtual_ip =
                                    crate::net_utils::local_ip_for(Some(&source.ip().to_string()))
                                        .unwrap_or_else(|| self.virtual_ip.clone());
                                let response = self.payload_with(&virtual_ip);
                                let destination = SocketAddr::from((source.ip(), source.port()));
                                if let Err(error) =
                                    self.socket.send_to(response.as_bytes(), destination)
                                {
                                    warn!("sdp query response {} failed: {}", destination, error);
                                } else {
                                    debug!("sdp query response sent to {}", destination);
                                }
                            }
                        } else if let Some(state) = state.as_ref() {
                            self.record_announce(state, packet, source, &local_ips);
                        }
                    }
                    Err(error)
                        if matches!(
                            error.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                        ) => {}
                    Err(error) => warn!("sdp query receive failed: {}", error),
                }

                // Drain replies on our active discovery socket and on port 10151
                // so the kernel receive queue never backs up.
                self.drain_announces(&self.discover_socket, state.as_ref(), &local_ips);
                self.drain_announces(&self.socket, state.as_ref(), &local_ips);

                if worker_cancelled.load(Ordering::Acquire) {
                    break;
                }
                if last_announce.is_none_or(|t| t.elapsed() >= Duration::from_secs(2)) {
                    self.announce_once(peer_provider());
                    last_announce = Some(Instant::now());
                }

                let senseless_due =
                    last_senseless.is_none_or(|t| t.elapsed() >= Duration::from_secs(5));
                let manual_requested = state
                    .as_ref()
                    .is_some_and(|state| state.take_discovery_request());
                let due_periodic = state.is_some()
                    && last_query.is_none_or(|t| t.elapsed() >= DISCOVERY_QUERY_INTERVAL);
                let due_manual = state.is_some()
                    && manual_requested
                    && last_query.is_none_or(|t| t.elapsed() >= DISCOVERY_MANUAL_COOLDOWN);
                // Senseless and SDP query share the same loop-local network view.
                let interfaces = (senseless_due || due_periodic || due_manual)
                    .then(crate::net_utils::private_ipv4_interfaces);

                if senseless_due {
                    self.senseless_once(interfaces.as_deref().unwrap_or_default());
                    last_senseless = Some(Instant::now());
                }

                if let Some(state) = state.as_ref() {
                    if due_periodic || due_manual {
                        let interfaces = interfaces.as_deref().unwrap_or_default();
                        local_ips = interfaces.iter().map(|iface| iface.addr).collect();
                        self.query_once_on(interfaces);
                        last_query = Some(Instant::now());
                    }
                    if last_prune.elapsed() >= Duration::from_secs(2) {
                        if state.prune_discovered_devices(now_unix_secs(), DISCOVERY_TTL_SECS) {
                            state.broadcast_discovered_devices();
                        }
                        last_prune = Instant::now();
                    }
                }
            }
            // Release resources before completing the JoinHandle, including when
            // cancellation arrives before the first receive iteration.
            drop(self);
        });
        AnnouncerTask {
            cancelled,
            worker: Some(worker),
        }
    }

    fn drain_announces(
        &self,
        socket: &UdpSocket,
        state: Option<&crate::state::AppState>,
        local_ips: &[Ipv4Addr],
    ) {
        let mut buf = [0u8; 2048];
        for _ in 0..32 {
            match socket.recv_from(&mut buf) {
                Ok((size, source)) => {
                    if let Some(state) = state {
                        let packet = &buf[..size];
                        if packet.starts_with(b"SENSELESS-ACK") {
                            self.maybe_auto_connect(packet, source, state, local_ips);
                        } else {
                            self.record_announce(state, packet, source, local_ips);
                        }
                    }
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                    ) =>
                {
                    break;
                }
                Err(error) => {
                    debug!("sdp announce receive failed: {}", error);
                    break;
                }
            }
        }
    }

    /// Zero-click reconnect: the phone answers our SENSELESS multicast with
    /// SENSELESS-ACK once it is back on the LAN. If the digest matches our
    /// account, dial it back with Oobkey (no user confirmation on either side).
    fn maybe_auto_connect(
        &self,
        packet: &[u8],
        source: SocketAddr,
        state: &crate::state::AppState,
        local_ips: &[Ipv4Addr],
    ) {
        if is_local_ip(source.ip(), local_ips) {
            return;
        }
        let Some(ack) = parse_senseless_ack(packet) else {
            return;
        };
        if let Err(reason) = validate_senseless_ack(&ack, &self.account_digest) {
            debug!("senseless-ack from {} ignored: {}", source.ip(), reason);
            return;
        }
        let device_id = ack.pdid.to_ascii_uppercase();
        if state
            .devices
            .try_read()
            .is_ok_and(|devices| devices.contains_key(&device_id))
        {
            debug!(
                "senseless-ack from {} skipped: {} already connected",
                source.ip(),
                device_id
            );
            return;
        }
        static LAST_AUTO: std::sync::Mutex<Vec<(IpAddr, Instant)>> =
            std::sync::Mutex::new(Vec::new());
        let ip = source.ip();
        let now = Instant::now();
        {
            let Ok(mut recent) = LAST_AUTO.lock() else {
                return;
            };
            recent.retain(|(_, seen)| now.duration_since(*seen) < Duration::from_secs(15));
            if recent.iter().any(|(seen_ip, _)| *seen_ip == ip) {
                return;
            }
            recent.push((ip, now));
        }
        let port = crate::reverse::REVERSE_SCP_PORT;
        let state = state.clone();
        info!(
            "senseless-ack from {} ({}): starting Oobkey auto connect to {}:{}",
            ip, device_id, ip, port
        );
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                if let Err(error) =
                    crate::reverse::connect_oobkey(ip, port, device_id.clone(), state).await
                {
                    debug!("senseless auto connect to {} ended: {}", device_id, error);
                }
            });
        }
    }

    fn record_announce(
        &self,
        state: &crate::state::AppState,
        packet: &[u8],
        source: SocketAddr,
        local_ips: &[Ipv4Addr],
    ) {
        if is_local_ip(source.ip(), local_ips) {
            return;
        }
        let Some(device) = parse_announce(packet, source.ip(), &self.pdid, now_unix_secs()) else {
            return;
        };
        if let SocketAddr::V4(v4) = source {
            crate::net_utils::remember_lan_peer(*v4.ip());
        }
        if state.upsert_discovered_device(device.clone()) {
            info!(
                "sdp discovered peer {} ({}, type={}, {}:{})",
                device.device_name,
                device.device_id,
                device.device_type,
                device.ip_address,
                device.port
            );
            state.broadcast_discovered_devices();
        }
    }
}

#[cfg(unix)]
fn set_multicast_if_v4(socket: &UdpSocket, addr: Ipv4Addr) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    let in_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(addr.octets()),
    };
    // SAFETY: `socket` is an open IPv4 UDP file descriptor and `in_addr` is a
    // properly aligned `libc::in_addr` with matching byte size.
    let rc = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            libc::IPPROTO_IP,
            libc::IP_MULTICAST_IF,
            (&in_addr as *const libc::in_addr).cast(),
            std::mem::size_of::<libc::in_addr>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(unix))]
fn set_multicast_if_v4(_socket: &UdpSocket, _addr: Ipv4Addr) -> std::io::Result<()> {
    Ok(())
}

fn is_local_ip(ip: IpAddr, local_ips: &[Ipv4Addr]) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || local_ips.contains(&v4),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

struct SenselessAck {
    pdid: String,
    account_digest: Option<String>,
    connect_port: Option<u16>,
    device_type: Option<u64>,
}

/// Auto-connect requires a complete, matching phone ACK: no missing identity
/// fields and no arbitrary target port supplied by the packet.
fn validate_senseless_ack(ack: &SenselessAck, account_digest: &str) -> Result<(), &'static str> {
    if ack.pdid.len() != 12 || !ack.pdid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid PDID");
    }
    match ack.account_digest.as_deref() {
        None => return Err("missing AD"),
        Some(digest) if !digest.eq_ignore_ascii_case(account_digest) => {
            return Err("account digest mismatch");
        }
        Some(_) => {}
    }
    if ack.device_type != Some(8) {
        return Err("missing or invalid DT");
    }
    if ack.connect_port != Some(crate::reverse::REVERSE_SCP_PORT) {
        return Err("unexpected CSP port");
    }
    Ok(())
}

/// Parses the phone's unicast `SENSELESS-ACK` reply (CSP = phone SCP port).
fn parse_senseless_ack(packet: &[u8]) -> Option<SenselessAck> {
    let text = std::str::from_utf8(packet).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    if !first.starts_with("SENSELESS-ACK") {
        return None;
    }
    let mut pdid = None;
    let mut account_digest = None;
    let mut connect_port = None;
    let mut device_type = None;
    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key.eq_ignore_ascii_case("PDID") && !value.is_empty() {
            pdid = Some(value.to_ascii_uppercase());
        } else if key.eq_ignore_ascii_case("AD") && !value.is_empty() {
            account_digest = Some(value.to_string());
        } else if key.eq_ignore_ascii_case("CSP") {
            connect_port = value.parse::<u16>().ok().filter(|&p| p != 0);
        } else if key.eq_ignore_ascii_case("DT") {
            device_type = value.parse::<u64>().ok();
        }
    }
    Some(SenselessAck {
        pdid: pdid?,
        account_digest,
        connect_port,
        device_type,
    })
}

/// Parses an incoming SDP `ANNOUNCE` packet into a [`DiscoveredDevice`].
///
/// Uses the UDP packet's `source_ip` as the reachable LAN address rather than
/// `VIRTUAL_IP`, because ColorOS phones may advertise a non-LAN virtual IP.
pub fn parse_announce(
    packet: &[u8],
    source_ip: IpAddr,
    self_pdid: &str,
    now_secs: u64,
) -> Option<crate::state::DiscoveredDevice> {
    let text = std::str::from_utf8(packet).ok()?;
    let mut lines = text.lines();
    let first = lines.next()?.trim();
    if !first.starts_with("ANNOUNCE ") {
        return None;
    }

    let mut man = None;
    let mut ns = None;
    let mut pdid = None;
    let mut dn = None;
    let mut dt: Option<u64> = None;
    let mut csp: Option<u16> = None;

    for line in lines {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let value = value.trim();
        if key.eq_ignore_ascii_case("MAN") {
            man = Some(value);
        } else if key.eq_ignore_ascii_case("NS") {
            ns = Some(value);
        } else if key.eq_ignore_ascii_case("PDID") {
            if !value.is_empty() {
                pdid = Some(value.to_ascii_uppercase());
            }
        } else if key.eq_ignore_ascii_case("DN") {
            if !value.is_empty() {
                dn = Some(value.to_string());
            }
        } else if key.eq_ignore_ascii_case("DT") {
            dt = value.parse::<u64>().ok();
        } else if key.eq_ignore_ascii_case("CSP") {
            csp = value.parse::<u16>().ok().filter(|&p| p != 0);
        }
    }

    if !man.is_some_and(|v| v.contains("sdp/1"))
        && !ns.is_some_and(|v| v == "scp.device" || v == "sdp/announce")
    {
        return None;
    }
    let pdid = pdid?;
    if pdid.len() > 64
        || !pdid
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        || pdid.eq_ignore_ascii_case(self_pdid)
    {
        return None;
    }
    // Ignore other desktops advertising on the same LAN.
    let dt_val = dt.unwrap_or(0);
    if dt_val == u64::from(DEVICE_TYPE_PC) {
        return None;
    }

    let device_name = dn
        .map(|name| {
            name.chars()
                .filter(|c| !c.is_control())
                .take(64)
                .collect::<String>()
        })
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| pdid.clone());
    Some(crate::state::DiscoveredDevice {
        device_id: pdid,
        device_name,
        device_type: crate::state::device_type_name(dt_val).to_string(),
        ip_address: source_ip.to_string(),
        port: csp.unwrap_or(crate::reverse::REVERSE_SCP_PORT),
        last_seen: now_secs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn announcer() -> Announcer {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let query_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let discover_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        query_socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        socket
            .set_write_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        socket.set_nonblocking(true).unwrap();
        discover_socket
            .set_write_timeout(Some(Duration::from_millis(20)))
            .unwrap();
        discover_socket.set_nonblocking(true).unwrap();
        Announcer {
            socket,
            query_socket,
            discover_socket,
            pdid: "abcdef012345".into(),
            display_name: "SDP lifecycle test".into(),
            connect_port: 10150,
            account_digest: "456564".into(),
            official_sdp: true,
            virtual_ip: "127.0.0.1".into(),
            private_broadcasts: Vec::new(),
        }
    }

    async fn rebind_after_shutdown(address: SocketAddr) {
        // Concurrent process-spawn tests can briefly inherit CLOEXEC sockets
        // across fork. A real leak must still fail within the shutdown bound.
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match UdpSocket::bind(address) {
                    Ok(socket) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => {
                        tokio::time::sleep(Duration::from_millis(1)).await;
                    }
                    Err(error) => panic!("cannot rebind {address}: {error}"),
                }
            }
        })
        .await
        .expect("discovery socket was not released");
    }

    #[tokio::test]
    async fn shutdown_joins_the_worker_and_releases_both_sockets() {
        let announcer = announcer();
        let source = announcer.socket.local_addr().unwrap();
        let query = announcer.query_socket.local_addr().unwrap();
        let client = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let task = announcer.spawn(|| None);
        client
            .send_to(b"QUERY * HTTP/1.1\r\nNS: scp.device\r\n\r\n", query)
            .await
            .unwrap();
        let mut response = [0u8; 2048];
        let (size, sender) =
            tokio::time::timeout(Duration::from_secs(2), client.recv_from(&mut response))
                .await
                .unwrap()
                .unwrap();
        assert!(response[..size].starts_with(b"ANNOUNCE "));
        assert_eq!(sender, source);

        tokio::time::timeout(Duration::from_secs(2), task.shutdown())
            .await
            .unwrap()
            .unwrap();
        rebind_after_shutdown(source).await;
        rebind_after_shutdown(query).await;
    }

    #[tokio::test]
    async fn dropped_handle_cancels_the_blocking_worker() {
        let announcer = announcer();
        let query = announcer.query_socket.local_addr().unwrap();
        let mut task = announcer.spawn(|| None);
        let worker = task.worker.take().unwrap();
        drop(task);
        tokio::time::timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap();
        rebind_after_shutdown(query).await;
    }

    #[test]
    fn parses_phone_announce_using_source_ip_and_ignores_pc_or_self() {
        let packet = concat!(
            "ANNOUNCE * HTTP/1.1\r\n",
            "MAN: \"sdp/1\"\r\n",
            "NS: scp.device\r\n",
            "DSP: 10151\r\n",
            "CSP: 10152\r\n",
            "DMS: 0\r\n",
            "PDID: c77c702ec021\r\n",
            "AD: 989A18\r\n",
            "DT: 8\r\n",
            "DN: 一加 15T\r\n",
            "VIRTUAL_IP: 172.30.226.184\r\n",
            "NSDATA: \r\n\r\n"
        );
        let parsed = parse_announce(
            packet.as_bytes(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 10, 210)),
            "ABCDEF012345",
            1000,
        )
        .expect("phone announce should parse");
        assert_eq!(parsed.device_id, "C77C702EC021");
        assert_eq!(parsed.device_name, "一加 15T");
        assert_eq!(parsed.device_type, "phone");
        assert_eq!(parsed.ip_address, "192.168.10.210");
        assert_eq!(parsed.port, 10152);
        assert_eq!(parsed.last_seen, 1000);

        // Self PDID is ignored.
        assert!(
            parse_announce(
                packet.as_bytes(),
                IpAddr::V4(Ipv4Addr::new(192, 168, 10, 210)),
                "C77C702EC021",
                1000,
            )
            .is_none()
        );

        // Other PCs (DT: 6) are ignored.
        let pc_packet = packet.replace("DT: 8", "DT: 6");
        assert!(
            parse_announce(
                pc_packet.as_bytes(),
                IpAddr::V4(Ipv4Addr::new(192, 168, 10, 211)),
                "ABCDEF012345",
                1000,
            )
            .is_none()
        );

        // Missing CSP falls back to REVERSE_SCP_PORT.
        let no_csp = packet
            .replace("CSP: 10152\r\n", "")
            .replace("DT: 8", "DT: 10");
        let tablet = parse_announce(
            no_csp.as_bytes(),
            IpAddr::V4(Ipv4Addr::new(192, 168, 10, 212)),
            "ABCDEF012345",
            1001,
        )
        .expect("tablet announce should parse");
        assert_eq!(tablet.device_type, "tablet");
        assert_eq!(tablet.port, crate::reverse::REVERSE_SCP_PORT);
    }

    #[test]
    fn query_payload_includes_full_sdp_identity_headers() {
        let announcer = announcer();
        let query = announcer.query_payload_with("192.168.10.207", 45678);
        assert!(query.starts_with("QUERY * HTTP/1.1\r\n"));
        assert!(query.contains("MAN: \"sdp/1\"\r\n"));
        assert!(query.contains("NS: scp.device\r\n"));
        assert!(query.contains("DSP: 45678\r\n"));
        assert!(query.contains("CSP: 10150\r\n"));
        assert!(query.contains("PDID: ABCDEF012345\r\n"));
        assert!(query.contains("DT: 6\r\n"));
        assert!(query.contains("DN: SDP lifecycle test\r\n"));
        assert!(query.contains("VIRTUAL_IP: 192.168.10.207\r\n"));
    }

    #[test]
    fn senseless_ack_validation_requires_matching_identity_phone_and_scp_port() {
        let packet = |extra: &str| {
            format!(
                "SENSELESS-ACK * HTTP/1.1\r\nPDID: 1853EFFA1970\r\nDT: 8\r\nCSP: 10152\r\n{extra}\r\n"
            )
        };
        let parse = |text: String| parse_senseless_ack(text.as_bytes()).expect("must parse");

        let valid = parse(packet("AD: 10F890\r\n"));
        assert_eq!(validate_senseless_ack(&valid, "10f890"), Ok(()));

        let missing_ad = parse(packet(""));
        assert_eq!(
            validate_senseless_ack(&missing_ad, "10F890"),
            Err("missing AD")
        );
        let wrong_ad = parse(packet("AD: 456564\r\n"));
        assert_eq!(
            validate_senseless_ack(&wrong_ad, "10F890"),
            Err("account digest mismatch")
        );
        let missing_dt = parse(
            "SENSELESS-ACK * HTTP/1.1\r\nPDID: 1853EFFA1970\r\nCSP: 10152\r\nAD: 10F890\r\n\r\n"
                .to_string(),
        );
        assert_eq!(
            validate_senseless_ack(&missing_dt, "10F890"),
            Err("missing or invalid DT")
        );
        let tablet = parse(
            "SENSELESS-ACK * HTTP/1.1\r\nPDID: 1853EFFA1970\r\nDT: 10\r\nCSP: 10152\r\nAD: 10F890\r\n\r\n"
                .to_string(),
        );
        assert_eq!(
            validate_senseless_ack(&tablet, "10F890"),
            Err("missing or invalid DT")
        );
        let wrong_port = parse(
            "SENSELESS-ACK * HTTP/1.1\r\nPDID: 1853EFFA1970\r\nDT: 8\r\nCSP: 12345\r\nAD: 10F890\r\n\r\n"
                .to_string(),
        );
        assert_eq!(
            validate_senseless_ack(&wrong_port, "10F890"),
            Err("unexpected CSP port")
        );
        let missing_port = parse(
            "SENSELESS-ACK * HTTP/1.1\r\nPDID: 1853EFFA1970\r\nDT: 8\r\nAD: 10F890\r\n\r\n"
                .to_string(),
        );
        assert_eq!(
            validate_senseless_ack(&missing_port, "10F890"),
            Err("unexpected CSP port")
        );
        let bad_pdid = parse(
            "SENSELESS-ACK * HTTP/1.1\r\nPDID: NOTHEX\r\nDT: 8\r\nCSP: 10152\r\nAD: 10F890\r\n\r\n"
                .to_string(),
        );
        assert_eq!(
            validate_senseless_ack(&bad_pdid, "10F890"),
            Err("invalid PDID")
        );
    }
}
