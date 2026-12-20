//! Rootless user-mode network backend ("slirp-lite") for rbrix.
//!
//! [`UserNet`] exchanges raw Ethernet frames with an emulated NIC: the guest's
//! TX frames go into [`UserNet::handle_tx_frame`], and frames bound for the
//! guest's RX path come out of [`UserNet::poll`].
//!
//! The MVP provides:
//!
//! * ARP replies for the virtual gateway `10.0.2.2` (and `10.0.2.3`) using the
//!   virtual host MAC [`HOST_MAC`], with the guest expected at [`GUEST_MAC`].
//! * ICMP echo replies for the virtual host address (useful for `ping`).
//! * A guest-initiated TCP proxy: a SYN to `10.0.2.2:<port>` opens a
//!   `std::net::TcpStream` to `127.0.0.1:<port>` on the host. Payload is
//!   forwarded in both directions with proper sequence/ack tracking, window
//!   flow control, simple retransmission, and FIN/RST handling.
//!
//! Everything is `std`-only and defensive against malformed or truncated
//! frames. Non-IPv4/ARP frames are ignored.

#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpStream};
use std::time::{Duration, Instant};

/// Guest Ethernet MAC expected by the backend.
pub const GUEST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
/// Virtual host/gateway Ethernet MAC.
pub const HOST_MAC: [u8; 6] = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
/// Guest IPv4 address (informational; the guest may pick its own).
pub const GUEST_IP: [u8; 4] = [10, 0, 2, 15];
/// Virtual gateway / host IPv4 address.
pub const HOST_IP: [u8; 4] = [10, 0, 2, 2];
/// Secondary virtual host IPv4 address.
pub const HOST_IP2: [u8; 4] = [10, 0, 2, 3];

const ETH_HEADER_LEN: usize = 14;
const ETHERTYPE_IPV4: u16 = 0x0800;
const ETHERTYPE_ARP: u16 = 0x0806;
const IPV4_MIN_HEADER_LEN: usize = 20;
const TCP_MIN_HEADER_LEN: usize = 20;
const TCP_MAX_PAYLOAD: usize = 1460;
const TCP_MSS: u16 = 1460;
const ADVERTISED_WINDOW: u16 = 65535;
const MAX_INFLIGHT: usize = 65535;
/// Total bytes we are willing to buffer per direction of a connection.
const MAX_RECEIVE_BUFFER: usize = 65536;
const MAX_OOO_SEGMENTS: usize = 32;
const RETRANSMIT_TIMEOUT: Duration = Duration::from_millis(200);
const TIME_WAIT_DURATION: Duration = Duration::from_secs(1);

const TCP_FIN: u8 = 0x01;
const TCP_SYN: u8 = 0x02;
const TCP_RST: u8 = 0x04;
const TCP_PSH: u8 = 0x08;
const TCP_ACK: u8 = 0x10;

/// MSS=1460 option for SYN-ACK segments.
const MSS_OPTION: [u8; 4] = [2, 4, 0x05, 0xb4];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
struct ConnKey {
    guest_ip: [u8; 4],
    guest_port: u16,
    dst_ip: [u8; 4],
    dst_port: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum TcpState {
    /// Guest's SYN was received, SYN-ACK sent; waiting for the final ACK.
    SynReceived,
    /// Handshake complete, data may flow in both directions.
    Established,
    /// Both directions have finished; keep briefly for stray ACKs/FINs.
    TimeWait,
}

struct TcpConn {
    stream: Option<TcpStream>,
    state: TcpState,
    /// Guest initial sequence number.
    irs: u32,
    /// Our initial sequence number.
    iss: u32,
    snd_una: u32,
    snd_nxt: u32,
    rcv_nxt: u32,
    guest_wnd: u32,
    guest_mss: u16,
    /// Outbound host bytes that have been sent but not yet ACKed. Starts at
    /// `snd_una`.
    unacked: Vec<u8>,
    /// In-order guest bytes accepted but not yet written to the host socket.
    to_host: Vec<u8>,
    /// Out-of-order guest segments buffered until the gap fills.
    ooo: Vec<(u32, Vec<u8>)>,
    ooo_bytes: usize,
    our_fin_sent: bool,
    our_fin_acked: bool,
    guest_fin_received: bool,
    host_eof: bool,
    write_closed: bool,
    host_write_shutdown: bool,
    last_tx: Instant,
    time_wait_until: Instant,
}

impl TcpConn {
    fn receive_window(&self) -> u16 {
        let used = self.to_host.len().saturating_add(self.ooo_bytes);
        let room = MAX_RECEIVE_BUFFER.saturating_sub(used);
        room.min(ADVERTISED_WINDOW as usize) as u16
    }

    fn mark_time_wait(&mut self, now: Instant) {
        self.state = TcpState::TimeWait;
        self.time_wait_until = now + TIME_WAIT_DURATION;
        self.stream = None;
        self.unacked.clear();
        self.to_host.clear();
        self.ooo.clear();
        self.ooo_bytes = 0;
    }

    /// Accept guest payload at `seq`, handling duplicates, overlaps and simple
    /// out-of-order reassembly. Advances `rcv_nxt` and appends contiguous data
    /// to `to_host`.
    fn accept_data(&mut self, seq: u32, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let diff = seq.wrapping_sub(self.rcv_nxt) as i32;
        if diff > 0 {
            // Future data (gap ahead): buffer it if it fits.
            if (diff as usize) < MAX_RECEIVE_BUFFER
                && self.ooo.len() < MAX_OOO_SEGMENTS
                && self
                    .ooo_bytes
                    .saturating_add(data.len())
                    .saturating_add(self.to_host.len())
                    <= MAX_RECEIVE_BUFFER
                && !self
                    .ooo
                    .iter()
                    .any(|(s, d)| *s == seq && d.as_slice() == data)
            {
                self.ooo.push((seq, data.to_vec()));
                self.ooo_bytes = self.ooo_bytes.saturating_add(data.len());
            }
            return;
        }

        // Segment starts at or before rcv_nxt; discard entirely old bytes.
        let end_rel = (diff as i64) + (data.len() as i64);
        if end_rel <= 0 {
            return;
        }
        let skip = (-diff) as usize;
        let new_data = &data[skip..];
        let room = MAX_RECEIVE_BUFFER.saturating_sub(self.to_host.len());
        let take = new_data.len().min(room);
        if take > 0 {
            self.to_host.extend_from_slice(&new_data[..take]);
            self.rcv_nxt = self.rcv_nxt.wrapping_add(take as u32);
        }
        self.drain_ooo();
    }

    fn drain_ooo(&mut self) {
        loop {
            let mut found: Option<usize> = None;
            for (i, (s, d)) in self.ooo.iter().enumerate() {
                let diff = s.wrapping_sub(self.rcv_nxt) as i32;
                let end = (diff as i64) + (d.len() as i64);
                if diff <= 0 && end > 0 {
                    found = Some(i);
                    break;
                }
            }
            let Some(i) = found else { break };
            let (seg_seq, seg_data) = self.ooo.remove(i);
            self.ooo_bytes = self.ooo_bytes.saturating_sub(seg_data.len());
            let diff = seg_seq.wrapping_sub(self.rcv_nxt) as i32;
            if diff > 0 {
                // Cannot happen while rcv_nxt is monotonic, but keep it safe.
                self.ooo_bytes = self.ooo_bytes.saturating_add(seg_data.len());
                self.ooo.push((seg_seq, seg_data));
                break;
            }
            let skip = (-diff) as usize;
            if skip >= seg_data.len() {
                continue;
            }
            let new_data = &seg_data[skip..];
            let room = MAX_RECEIVE_BUFFER.saturating_sub(self.to_host.len());
            let take = new_data.len().min(room);
            if take > 0 {
                self.to_host.extend_from_slice(&new_data[..take]);
                self.rcv_nxt = self.rcv_nxt.wrapping_add(take as u32);
            }
        }
    }
}

/// Rootless user-mode network backend.
pub struct UserNet {
    rx_queue: VecDeque<Vec<u8>>,
    conns: HashMap<ConnKey, TcpConn>,
    next_isn: u32,
    ip_id: u16,
}

impl UserNet {
    /// Create a fresh backend with no connections.
    pub fn new() -> Self {
        Self {
            rx_queue: VecDeque::new(),
            conns: HashMap::new(),
            next_isn: 0x2000_0000,
            ip_id: 1,
        }
    }

    /// Ethernet MAC address the guest NIC should use.
    pub fn guest_mac(&self) -> [u8; 6] {
        GUEST_MAC
    }

    /// Feed one Ethernet frame transmitted by the guest.
    pub fn handle_tx_frame(&mut self, frame: &[u8]) {
        if frame.len() < ETH_HEADER_LEN {
            return;
        }
        let dst_mac = &frame[0..6];
        let broadcast = [0xffu8; 6];
        if dst_mac != &HOST_MAC[..] && dst_mac != &broadcast[..] {
            return;
        }
        let ethertype = be16(&frame[12..14]);
        match ethertype {
            ETHERTYPE_ARP => self.handle_arp(frame),
            ETHERTYPE_IPV4 => self.handle_ipv4(frame),
            _ => {}
        }
    }

    /// Drive non-blocking host sockets and return all queued guest-bound
    /// Ethernet frames ready right now.
    pub fn poll(&mut self) -> Vec<Vec<u8>> {
        let now = Instant::now();
        let mut conns = std::mem::take(&mut self.conns);
        let keys: Vec<ConnKey> = conns.keys().copied().collect();

        for key in keys {
            let Some(mut conn) = conns.remove(&key) else {
                continue;
            };

            if conn.state == TcpState::TimeWait {
                if now < conn.time_wait_until {
                    conns.insert(key, conn);
                }
                continue;
            }

            if conn.state == TcpState::SynReceived {
                if now.duration_since(conn.last_tx) >= RETRANSMIT_TIMEOUT {
                    let iss = conn.iss;
                    let rcv_nxt = conn.rcv_nxt;
                    self.emit_tcp_segment(
                        &key,
                        iss,
                        rcv_nxt,
                        TCP_SYN | TCP_ACK,
                        ADVERTISED_WINDOW,
                        &MSS_OPTION,
                        &[],
                    );
                    conn.last_tx = now;
                }
                conns.insert(key, conn);
                continue;
            }

            let mut stream = conn.stream.take();
            if let Some(s) = stream.as_mut() {
                // Flush guest data to the host socket.
                if conn.write_closed {
                    conn.to_host.clear();
                } else {
                    while !conn.to_host.is_empty() {
                        match s.write(&conn.to_host) {
                            Ok(0) => {
                                conn.write_closed = true;
                                conn.to_host.clear();
                                break;
                            }
                            Ok(n) => {
                                conn.to_host.drain(..n);
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => {
                                conn.write_closed = true;
                                conn.to_host.clear();
                                break;
                            }
                        }
                    }
                }
                if conn.guest_fin_received && conn.to_host.is_empty() && !conn.host_write_shutdown {
                    let _ = s.shutdown(Shutdown::Write);
                    conn.host_write_shutdown = true;
                }

                // Read host response bytes and forward to the guest.
                if !conn.host_eof && !conn.our_fin_sent {
                    let mut buf = [0u8; TCP_MAX_PAYLOAD];
                    loop {
                        let cap = (conn.guest_wnd as usize).min(MAX_INFLIGHT);
                        let inflight = conn.unacked.len();
                        if inflight >= cap {
                            break;
                        }
                        let mss = (conn.guest_mss.max(64) as usize).min(TCP_MAX_PAYLOAD);
                        let want = (cap - inflight).min(mss).min(buf.len());
                        if want == 0 {
                            break;
                        }
                        match s.read(&mut buf[..want]) {
                            Ok(0) => {
                                conn.host_eof = true;
                                break;
                            }
                            Ok(n) => {
                                let seq = conn.snd_nxt;
                                let ack = conn.rcv_nxt;
                                let wnd = conn.receive_window();
                                self.emit_tcp_segment(
                                    &key,
                                    seq,
                                    ack,
                                    TCP_ACK | TCP_PSH,
                                    wnd,
                                    &[],
                                    &buf[..n],
                                );
                                conn.unacked.extend_from_slice(&buf[..n]);
                                conn.snd_nxt = conn.snd_nxt.wrapping_add(n as u32);
                                conn.last_tx = now;
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                            Err(_) => {
                                conn.host_eof = true;
                                break;
                            }
                        }
                    }
                }
            } else {
                conn.to_host.clear();
                conn.host_eof = true;
            }

            // Send our FIN once the host has finished sending.
            if conn.host_eof && !conn.our_fin_sent {
                let seq = conn.snd_nxt;
                let ack = conn.rcv_nxt;
                let wnd = conn.receive_window();
                self.emit_tcp_segment(&key, seq, ack, TCP_FIN | TCP_ACK, wnd, &[], &[]);
                conn.snd_nxt = conn.snd_nxt.wrapping_add(1);
                conn.our_fin_sent = true;
                conn.last_tx = now;
            }

            // Simple retransmission of the oldest unacked data or FIN.
            if now.duration_since(conn.last_tx) >= RETRANSMIT_TIMEOUT {
                if !conn.unacked.is_empty() {
                    let mss = (conn.guest_mss.max(64) as usize).min(TCP_MAX_PAYLOAD);
                    let n = conn.unacked.len().min(mss);
                    let data = conn.unacked[..n].to_vec();
                    let seq = conn.snd_una;
                    let ack = conn.rcv_nxt;
                    let wnd = conn.receive_window();
                    self.emit_tcp_segment(&key, seq, ack, TCP_ACK | TCP_PSH, wnd, &[], &data);
                    conn.last_tx = now;
                } else if conn.our_fin_sent && conn.snd_una != conn.snd_nxt {
                    let seq = conn.snd_una;
                    let ack = conn.rcv_nxt;
                    let wnd = conn.receive_window();
                    self.emit_tcp_segment(&key, seq, ack, TCP_FIN | TCP_ACK, wnd, &[], &[]);
                    conn.last_tx = now;
                }
            }

            if conn.state == TcpState::TimeWait {
                conn.stream = None;
            } else {
                conn.stream = stream;
            }
            conns.insert(key, conn);
        }

        self.conns = conns;
        self.rx_queue.drain(..).collect()
    }

    /// True if there are queued frames or active connections. Useful for a
    /// runner loop deciding whether polling is still necessary.
    pub fn pending(&self) -> bool {
        !self.rx_queue.is_empty() || !self.conns.is_empty()
    }

    // ------------------------------------------------------------------
    // ARP
    // ------------------------------------------------------------------

    fn handle_arp(&mut self, frame: &[u8]) {
        let arp = match frame.get(ETH_HEADER_LEN..) {
            Some(a) if a.len() >= 28 => a,
            _ => return,
        };
        if be16(&arp[0..2]) != 1 || be16(&arp[2..4]) != ETHERTYPE_IPV4 {
            return;
        }
        if arp[4] != 6 || arp[5] != 4 {
            return;
        }
        let oper = be16(&arp[6..8]);
        if oper != 1 {
            return;
        }
        let sha = &arp[8..14];
        let spa = &arp[14..18];
        let tpa = &arp[24..28];
        if !is_virtual_ip(tpa) {
            return;
        }
        if sha == &[0u8; 6][..] {
            return;
        }

        let mut out = Vec::with_capacity(ETH_HEADER_LEN + 28);
        out.extend_from_slice(sha);
        out.extend_from_slice(&HOST_MAC);
        out.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        out.push(6);
        out.push(4);
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&HOST_MAC);
        out.extend_from_slice(tpa);
        out.extend_from_slice(sha);
        out.extend_from_slice(spa);
        self.rx_queue.push_back(out);
    }

    // ------------------------------------------------------------------
    // IPv4 / ICMP / TCP
    // ------------------------------------------------------------------

    fn handle_ipv4(&mut self, frame: &[u8]) {
        let ip = match frame.get(ETH_HEADER_LEN..) {
            Some(ip) if ip.len() >= IPV4_MIN_HEADER_LEN => ip,
            _ => return,
        };
        if ip[0] >> 4 != 4 {
            return;
        }
        let ihl = ((ip[0] & 0x0f) as usize) * 4;
        if ihl < IPV4_MIN_HEADER_LEN || ihl > ip.len() {
            return;
        }
        let total_len = be16(&ip[2..4]) as usize;
        if total_len < ihl || total_len > ip.len() {
            return;
        }
        if checksum(&ip[..ihl]) != 0 {
            return;
        }
        // Drop fragmented packets (we do not reassemble).
        if be16(&ip[6..8]) & 0x3fff != 0 {
            return;
        }
        let src_ip = [ip[12], ip[13], ip[14], ip[15]];
        let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
        if !is_virtual_ip(&dst_ip) {
            return;
        }
        let proto = ip[9];
        let payload = &ip[ihl..total_len];
        match proto {
            1 => self.handle_icmp(&src_ip, &dst_ip, payload),
            6 => self.handle_tcp(&src_ip, &dst_ip, payload),
            _ => {}
        }
    }

    fn handle_icmp(&mut self, src_ip: &[u8; 4], dst_ip: &[u8; 4], icmp: &[u8]) {
        if icmp.len() < 8 || icmp[0] != 8 || icmp[1] != 0 {
            return;
        }
        // Validate the incoming checksum (valid messages yield 0).
        if checksum(icmp) != 0 {
            return;
        }
        let mut reply = icmp.to_vec();
        reply[0] = 0; // echo reply
        reply[1] = 0;
        reply[2] = 0;
        reply[3] = 0;
        let csum = checksum(&reply);
        reply[2..4].copy_from_slice(&csum.to_be_bytes());
        self.emit_ipv4(src_ip, dst_ip, 1, &reply);
    }

    fn handle_tcp(&mut self, src_ip: &[u8; 4], dst_ip: &[u8; 4], seg: &[u8]) {
        if seg.len() < TCP_MIN_HEADER_LEN {
            return;
        }
        let doff = ((seg[12] >> 4) as usize) * 4;
        if doff < TCP_MIN_HEADER_LEN || doff > seg.len() {
            return;
        }
        if transport_checksum(src_ip, dst_ip, 6, seg) != 0 {
            return;
        }
        let src_port = be16(&seg[0..2]);
        let dst_port = be16(&seg[2..4]);
        let seq = be32(&seg[4..8]);
        let ack_num = be32(&seg[8..12]);
        let flags = seg[13];
        let window = be16(&seg[14..16]);
        let options = &seg[TCP_MIN_HEADER_LEN..doff];
        let payload = &seg[doff..];
        let key = ConnKey {
            guest_ip: *src_ip,
            guest_port: src_port,
            dst_ip: *dst_ip,
            dst_port,
        };
        if !is_virtual_ip(dst_ip) {
            return;
        }

        if flags & TCP_RST != 0 {
            self.conns.remove(&key);
            return;
        }

        if flags & TCP_SYN != 0 && flags & TCP_ACK == 0 {
            // Duplicate SYN for an already pending/established connection?
            if let Some(existing) = self.conns.get(&key) {
                if existing.state == TcpState::SynReceived && existing.irs == seq {
                    let iss = existing.iss;
                    let rcv_nxt = existing.rcv_nxt;
                    if let Some(c) = self.conns.get_mut(&key) {
                        c.last_tx = Instant::now();
                    }
                    self.emit_tcp_segment(
                        &key,
                        iss,
                        rcv_nxt,
                        TCP_SYN | TCP_ACK,
                        ADVERTISED_WINDOW,
                        &MSS_OPTION,
                        &[],
                    );
                    return;
                }
                if existing.state == TcpState::Established {
                    return;
                }
            }
            self.conns.remove(&key);

            let stream = match TcpStream::connect((Ipv4Addr::LOCALHOST, dst_port)) {
                Ok(s) => s,
                Err(_) => {
                    // Connection refused/unreachable: reply RST|ACK.
                    self.emit_tcp_segment(
                        &key,
                        0,
                        seq.wrapping_add(1),
                        TCP_RST | TCP_ACK,
                        0,
                        &[],
                        &[],
                    );
                    return;
                }
            };
            let _ = stream.set_nonblocking(true);
            let _ = stream.set_nodelay(true);

            let iss = self.next_isn;
            self.next_isn = self.next_isn.wrapping_add(0x0001_0000);
            let rcv_nxt = seq.wrapping_add(1);
            let guest_mss = parse_mss(options);
            let now = Instant::now();
            let conn = TcpConn {
                stream: Some(stream),
                state: TcpState::SynReceived,
                irs: seq,
                iss,
                snd_una: iss,
                snd_nxt: iss.wrapping_add(1),
                rcv_nxt,
                guest_wnd: window as u32,
                guest_mss,
                unacked: Vec::new(),
                to_host: Vec::new(),
                ooo: Vec::new(),
                ooo_bytes: 0,
                our_fin_sent: false,
                our_fin_acked: false,
                guest_fin_received: false,
                host_eof: false,
                write_closed: false,
                host_write_shutdown: false,
                last_tx: now,
                time_wait_until: now,
            };
            self.conns.insert(key, conn);
            self.emit_tcp_segment(
                &key,
                iss,
                rcv_nxt,
                TCP_SYN | TCP_ACK,
                ADVERTISED_WINDOW,
                &MSS_OPTION,
                &[],
            );
            return;
        }

        // Non-SYN segment: find the connection or send a reset.
        let Some(mut conn) = self.conns.remove(&key) else {
            if flags & TCP_ACK != 0 {
                self.emit_tcp_segment(&key, ack_num, 0, TCP_RST, 0, &[], &[]);
            } else {
                let mut seg_len = payload.len() as u32;
                if flags & TCP_SYN != 0 {
                    seg_len = seg_len.wrapping_add(1);
                }
                if flags & TCP_FIN != 0 {
                    seg_len = seg_len.wrapping_add(1);
                }
                let ack = seq.wrapping_add(seg_len);
                self.emit_tcp_segment(&key, 0, ack, TCP_RST | TCP_ACK, 0, &[], &[]);
            }
            return;
        };

        self.process_tcp_segment(&key, &mut conn, seq, ack_num, flags, window, payload);
        self.conns.insert(key, conn);
    }

    #[allow(clippy::too_many_arguments)]
    fn process_tcp_segment(
        &mut self,
        key: &ConnKey,
        conn: &mut TcpConn,
        seq: u32,
        ack_num: u32,
        flags: u8,
        window: u16,
        payload: &[u8],
    ) {
        if conn.state == TcpState::TimeWait {
            if flags & TCP_FIN != 0 {
                let seq_out = conn.snd_nxt;
                let ack_out = conn.rcv_nxt;
                let wnd = conn.receive_window();
                self.emit_tcp_segment(key, seq_out, ack_out, TCP_ACK, wnd, &[], &[]);
            }
            return;
        }

        if conn.state == TcpState::SynReceived {
            if flags & TCP_ACK == 0 {
                return;
            }
            if ack_num != conn.snd_nxt {
                return;
            }
            conn.state = TcpState::Established;
            conn.snd_una = ack_num;
            conn.guest_wnd = window as u32;
            conn.last_tx = Instant::now();
        } else if flags & TCP_ACK != 0 {
            conn.guest_wnd = window as u32;
            let in_range = seq_le(conn.snd_una, ack_num) && seq_le(ack_num, conn.snd_nxt);
            if in_range && ack_num != conn.snd_una {
                let diff = ack_num.wrapping_sub(conn.snd_una) as usize;
                let trim = diff.min(conn.unacked.len());
                conn.unacked.drain(..trim);
                conn.snd_una = ack_num;
                conn.last_tx = Instant::now();
                if conn.snd_una == conn.snd_nxt && conn.our_fin_sent {
                    conn.our_fin_acked = true;
                }
            }
        }

        // In-order data from the guest.
        if !payload.is_empty() && !conn.guest_fin_received && conn.state == TcpState::Established {
            conn.accept_data(seq, payload);
            let seq_out = conn.snd_nxt;
            let ack_out = conn.rcv_nxt;
            let wnd = conn.receive_window();
            self.emit_tcp_segment(key, seq_out, ack_out, TCP_ACK, wnd, &[], &[]);
        }

        // Guest FIN (only honored once all preceding data has arrived).
        if flags & TCP_FIN != 0 && !conn.guest_fin_received && conn.state == TcpState::Established {
            let fin_seq = seq.wrapping_add(payload.len() as u32);
            if fin_seq == conn.rcv_nxt {
                conn.rcv_nxt = conn.rcv_nxt.wrapping_add(1);
                conn.guest_fin_received = true;
                if let Some(stream) = conn.stream.as_ref() {
                    let _ = stream.shutdown(Shutdown::Write);
                }
                conn.host_write_shutdown = true;
                let seq_out = conn.snd_nxt;
                let ack_out = conn.rcv_nxt;
                let wnd = conn.receive_window();
                self.emit_tcp_segment(key, seq_out, ack_out, TCP_ACK, wnd, &[], &[]);
            }
        }

        if conn.guest_fin_received && conn.our_fin_acked {
            conn.mark_time_wait(Instant::now());
        }
    }

    // ------------------------------------------------------------------
    // Frame emission
    // ------------------------------------------------------------------

    fn emit_ipv4(&mut self, dst_ip: &[u8; 4], src_ip: &[u8; 4], proto: u8, payload: &[u8]) {
        let total_len = IPV4_MIN_HEADER_LEN + payload.len();
        if total_len > 1500 || total_len > u16::MAX as usize {
            return;
        }
        let mut ip = Vec::with_capacity(total_len);
        ip.push(0x45);
        ip.push(0x00);
        ip.extend_from_slice(&(total_len as u16).to_be_bytes());
        let id = self.ip_id;
        self.ip_id = self.ip_id.wrapping_add(1);
        ip.extend_from_slice(&id.to_be_bytes());
        ip.extend_from_slice(&[0x40, 0x00]); // don't fragment
        ip.push(64); // ttl
        ip.push(proto);
        ip.extend_from_slice(&[0x00, 0x00]);
        ip.extend_from_slice(src_ip);
        ip.extend_from_slice(dst_ip);
        let csum = checksum(&ip);
        ip[10..12].copy_from_slice(&csum.to_be_bytes());

        let mut frame = Vec::with_capacity(ETH_HEADER_LEN + total_len);
        frame.extend_from_slice(&GUEST_MAC);
        frame.extend_from_slice(&HOST_MAC);
        frame.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        frame.extend_from_slice(&ip);
        frame.extend_from_slice(payload);
        self.rx_queue.push_back(frame);
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_tcp_segment(
        &mut self,
        key: &ConnKey,
        seq: u32,
        ack: u32,
        flags: u8,
        window: u16,
        options: &[u8],
        payload: &[u8],
    ) {
        let header_len = TCP_MIN_HEADER_LEN + options.len();
        if header_len % 4 != 0 || header_len > 60 {
            return;
        }
        let total = header_len + payload.len();
        if total > u16::MAX as usize || total > 1500 - IPV4_MIN_HEADER_LEN {
            return;
        }
        let mut seg = Vec::with_capacity(total);
        seg.extend_from_slice(&key.dst_port.to_be_bytes());
        seg.extend_from_slice(&key.guest_port.to_be_bytes());
        seg.extend_from_slice(&seq.to_be_bytes());
        seg.extend_from_slice(&ack.to_be_bytes());
        seg.push(((header_len / 4) as u8) << 4);
        seg.push(flags);
        seg.extend_from_slice(&window.to_be_bytes());
        seg.extend_from_slice(&[0x00, 0x00]); // checksum placeholder
        seg.extend_from_slice(&[0x00, 0x00]); // urgent pointer
        seg.extend_from_slice(options);
        seg.extend_from_slice(payload);
        let csum = transport_checksum(&key.dst_ip, &key.guest_ip, 6, &seg);
        seg[16..18].copy_from_slice(&csum.to_be_bytes());
        self.emit_ipv4(&key.guest_ip, &key.dst_ip, 6, &seg);
    }
}

impl Default for UserNet {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Protocol helpers
// ---------------------------------------------------------------------------

fn is_virtual_ip(ip: &[u8]) -> bool {
    ip == &HOST_IP[..] || ip == &HOST_IP2[..]
}

fn be16(b: &[u8]) -> u16 {
    u16::from_be_bytes([b[0], b[1]])
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn seq_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

fn raw_sum(data: &[u8]) -> u32 {
    let mut sum = 0u32;
    let mut chunks = data.chunks_exact(2);
    for c in &mut chunks {
        sum = sum.wrapping_add(u16::from_be_bytes([c[0], c[1]]) as u32);
    }
    if let Some(&b) = chunks.remainder().first() {
        sum = sum.wrapping_add((b as u32) << 8);
    }
    sum
}

fn fold_sum(mut sum: u32) -> u16 {
    while sum >> 16 != 0 {
        sum = (sum & 0xffff) + (sum >> 16);
    }
    !(sum as u16)
}

/// Internet checksum of `data`. For a buffer that already includes a valid
/// checksum this returns 0.
fn checksum(data: &[u8]) -> u16 {
    fold_sum(raw_sum(data))
}

/// TCP/UDP checksum over pseudo-header + segment. Returns 0 for a segment
/// containing a valid checksum.
fn transport_checksum(src_ip: &[u8; 4], dst_ip: &[u8; 4], proto: u8, seg: &[u8]) -> u16 {
    let mut sum = 0u32;
    sum = sum.wrapping_add(raw_sum(src_ip));
    sum = sum.wrapping_add(raw_sum(dst_ip));
    sum = sum.wrapping_add(proto as u32);
    sum = sum.wrapping_add(seg.len() as u32);
    sum = sum.wrapping_add(raw_sum(seg));
    fold_sum(sum)
}

fn parse_mss(options: &[u8]) -> u16 {
    let mut i = 0usize;
    while i < options.len() {
        match options[i] {
            0 => break,
            1 => i += 1,
            kind => {
                if i + 1 >= options.len() {
                    break;
                }
                let len = options[i + 1] as usize;
                if len < 2 || i + len > options.len() {
                    break;
                }
                if kind == 2 && len == 4 {
                    let mss = be16(&options[i + 2..i + 4]);
                    if mss >= 64 {
                        return mss.min(TCP_MSS);
                    }
                }
                i += len;
            }
        }
    }
    TCP_MSS
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn guest_eth_ipv4(src_ip: [u8; 4], dst_ip: [u8; 4], proto: u8, payload: &[u8]) -> Vec<u8> {
        let total = IPV4_MIN_HEADER_LEN + payload.len();
        let mut ip = Vec::with_capacity(total);
        ip.push(0x45);
        ip.push(0x00);
        ip.extend_from_slice(&(total as u16).to_be_bytes());
        ip.extend_from_slice(&[0x00, 0x01, 0x40, 0x00]);
        ip.push(64);
        ip.push(proto);
        ip.extend_from_slice(&[0x00, 0x00]);
        ip.extend_from_slice(&src_ip);
        ip.extend_from_slice(&dst_ip);
        let c = checksum(&ip);
        ip[10..12].copy_from_slice(&c.to_be_bytes());

        let mut frame = Vec::with_capacity(ETH_HEADER_LEN + total);
        frame.extend_from_slice(&HOST_MAC);
        frame.extend_from_slice(&GUEST_MAC);
        frame.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        frame.extend_from_slice(&ip);
        frame.extend_from_slice(payload);
        frame
    }

    #[allow(clippy::too_many_arguments)]
    fn guest_tcp(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        window: u16,
        options: &[u8],
        payload: &[u8],
    ) -> Vec<u8> {
        let header_len = TCP_MIN_HEADER_LEN + options.len();
        let mut tcp = Vec::with_capacity(header_len + payload.len());
        tcp.extend_from_slice(&src_port.to_be_bytes());
        tcp.extend_from_slice(&dst_port.to_be_bytes());
        tcp.extend_from_slice(&seq.to_be_bytes());
        tcp.extend_from_slice(&ack.to_be_bytes());
        tcp.push(((header_len / 4) as u8) << 4);
        tcp.push(flags);
        tcp.extend_from_slice(&window.to_be_bytes());
        tcp.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
        tcp.extend_from_slice(options);
        tcp.extend_from_slice(payload);
        let c = transport_checksum(&src_ip, &dst_ip, 6, &tcp);
        tcp[16..18].copy_from_slice(&c.to_be_bytes());
        guest_eth_ipv4(src_ip, dst_ip, 6, &tcp)
    }

    #[derive(Debug)]
    struct ParsedTcp {
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        src_port: u16,
        dst_port: u16,
        seq: u32,
        ack: u32,
        flags: u8,
        window: u16,
        options: Vec<u8>,
        payload: Vec<u8>,
    }

    fn parse_tcp_frame(frame: &[u8]) -> ParsedTcp {
        assert!(frame.len() >= ETH_HEADER_LEN + IPV4_MIN_HEADER_LEN + TCP_MIN_HEADER_LEN);
        assert_eq!(&frame[0..6], &GUEST_MAC);
        assert_eq!(&frame[6..12], &HOST_MAC);
        assert_eq!(be16(&frame[12..14]), ETHERTYPE_IPV4);
        let ip = &frame[ETH_HEADER_LEN..];
        assert_eq!(ip[0] >> 4, 4);
        let ihl = ((ip[0] & 0x0f) as usize) * 4;
        assert!(ihl >= IPV4_MIN_HEADER_LEN);
        assert_eq!(checksum(&ip[..ihl]), 0);
        let total = be16(&ip[2..4]) as usize;
        assert!(total <= ip.len());
        assert_eq!(ip[9], 6);
        let src_ip = [ip[12], ip[13], ip[14], ip[15]];
        let dst_ip = [ip[16], ip[17], ip[18], ip[19]];
        let seg = &ip[ihl..total];
        assert_eq!(transport_checksum(&src_ip, &dst_ip, 6, seg), 0);
        let doff = ((seg[12] >> 4) as usize) * 4;
        assert!(doff >= TCP_MIN_HEADER_LEN && doff <= seg.len());
        ParsedTcp {
            src_ip,
            dst_ip,
            src_port: be16(&seg[0..2]),
            dst_port: be16(&seg[2..4]),
            seq: be32(&seg[4..8]),
            ack: be32(&seg[8..12]),
            flags: seg[13],
            window: be16(&seg[14..16]),
            options: seg[TCP_MIN_HEADER_LEN..doff].to_vec(),
            payload: seg[doff..].to_vec(),
        }
    }

    #[test]
    fn arp_reply_is_well_formed() {
        let mut net = UserNet::new();
        assert_eq!(net.guest_mac(), GUEST_MAC);
        assert!(!net.pending());

        let mut arp = Vec::new();
        arp.extend_from_slice(&[0xffu8; 6]);
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&ETHERTYPE_ARP.to_be_bytes());
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&ETHERTYPE_IPV4.to_be_bytes());
        arp.push(6);
        arp.push(4);
        arp.extend_from_slice(&1u16.to_be_bytes());
        arp.extend_from_slice(&GUEST_MAC);
        arp.extend_from_slice(&GUEST_IP);
        arp.extend_from_slice(&[0u8; 6]);
        arp.extend_from_slice(&HOST_IP);

        net.handle_tx_frame(&arp);
        assert!(net.pending());
        let frames = net.poll();
        assert_eq!(frames.len(), 1);
        assert!(!net.pending());
        assert!(net.poll().is_empty());

        let f = &frames[0];
        assert_eq!(&f[0..6], &GUEST_MAC);
        assert_eq!(&f[6..12], &HOST_MAC);
        assert_eq!(be16(&f[12..14]), ETHERTYPE_ARP);
        let a = &f[14..];
        assert_eq!(a.len(), 28);
        assert_eq!(be16(&a[0..2]), 1);
        assert_eq!(be16(&a[2..4]), ETHERTYPE_IPV4);
        assert_eq!(a[4], 6);
        assert_eq!(a[5], 4);
        assert_eq!(be16(&a[6..8]), 2);
        assert_eq!(&a[8..14], &HOST_MAC);
        assert_eq!(&a[14..18], &HOST_IP);
        assert_eq!(&a[18..24], &GUEST_MAC);
        assert_eq!(&a[24..28], &GUEST_IP);

        // ARP for an address we do not own is ignored.
        let mut other = arp.clone();
        other[14 + 24..14 + 28].copy_from_slice(&[10, 0, 2, 99]);
        net.handle_tx_frame(&other);
        assert!(net.poll().is_empty());
    }

    #[test]
    fn checksums_and_malformed_frames() {
        let frame = guest_tcp(
            GUEST_IP,
            HOST_IP,
            1234,
            80,
            100,
            0,
            TCP_SYN,
            65535,
            &MSS_OPTION,
            &[],
        );
        let ip = &frame[14..];
        assert_eq!(checksum(&ip[..20]), 0);
        let seg = &ip[20..];
        assert_eq!(transport_checksum(&GUEST_IP, &HOST_IP, 6, seg), 0);
        assert_eq!(seg.len(), 24);

        let mut net = UserNet::new();
        // Truncated/odd frames must never panic.
        net.handle_tx_frame(&[]);
        net.handle_tx_frame(&[0u8; 13]);
        net.handle_tx_frame(&[0u8; 14]);
        net.handle_tx_frame(&frame[..20]);
        assert!(net.poll().is_empty());

        // Corrupted TCP checksum is dropped.
        let mut bad = frame.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0xff;
        net.handle_tx_frame(&bad);
        assert!(net.poll().is_empty());
    }

    #[test]
    fn icmp_echo_reply() {
        let mut icmp = vec![8, 0, 0, 0, 0x12, 0x34, 0x00, 0x01];
        icmp.extend_from_slice(b"ping");
        let c = checksum(&icmp);
        icmp[2..4].copy_from_slice(&c.to_be_bytes());
        let frame = guest_eth_ipv4(GUEST_IP, HOST_IP, 1, &icmp);

        let mut net = UserNet::new();
        net.handle_tx_frame(&frame);
        let frames = net.poll();
        assert_eq!(frames.len(), 1);
        let ip = &frames[0][14..];
        assert_eq!(checksum(&ip[..20]), 0);
        assert_eq!(&ip[12..16], &HOST_IP);
        assert_eq!(&ip[16..20], &GUEST_IP);
        assert_eq!(ip[9], 1);
        let reply = &ip[20..];
        assert_eq!(reply[0], 0);
        assert_eq!(reply[1], 0);
        assert_eq!(checksum(reply), 0);
        assert_eq!(&reply[8..], b"ping");
    }

    #[test]
    fn tcp_handshake_http_get_and_close() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 256];
            loop {
                let n = sock.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = sock.write_all(b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhello");
            let _ = sock.flush();
            req
        });

        let mut net = UserNet::new();
        let guest_port = 40000u16;
        let guest_isn = 1000u32;
        let mss_opt = [2u8, 4, 0x05, 0xb4];

        // SYN
        let syn = guest_tcp(
            GUEST_IP,
            HOST_IP,
            guest_port,
            port,
            guest_isn,
            0,
            TCP_SYN,
            64240,
            &mss_opt,
            &[],
        );
        net.handle_tx_frame(&syn);
        let out = net.poll();
        assert_eq!(out.len(), 1);
        let p = parse_tcp_frame(&out[0]);
        assert_eq!(p.src_ip, HOST_IP);
        assert_eq!(p.dst_ip, GUEST_IP);
        assert_eq!(p.src_port, port);
        assert_eq!(p.dst_port, guest_port);
        assert_eq!(p.flags & (TCP_SYN | TCP_ACK), TCP_SYN | TCP_ACK);
        assert_eq!(p.ack, guest_isn + 1);
        assert!(p.options.starts_with(&MSS_OPTION));
        assert_eq!(p.window, ADVERTISED_WINDOW);
        let server_isn = p.seq;
        let guest_seq = guest_isn + 1;
        let server_next = server_isn + 1;

        // Duplicate SYN before ACK: SYN-ACK is retransmitted with same ISN.
        net.handle_tx_frame(&syn);
        let out = net.poll();
        assert_eq!(out.len(), 1);
        let dup = parse_tcp_frame(&out[0]);
        assert_eq!(dup.flags & (TCP_SYN | TCP_ACK), TCP_SYN | TCP_ACK);
        assert_eq!(dup.seq, server_isn);
        assert_eq!(dup.ack, guest_seq);

        // Final ACK of handshake.
        let ack = guest_tcp(
            GUEST_IP,
            HOST_IP,
            guest_port,
            port,
            guest_seq,
            server_next,
            TCP_ACK,
            64240,
            &[],
            &[],
        );
        net.handle_tx_frame(&ack);
        assert!(net.poll().is_empty());

        let req = b"GET / HTTP/1.0\r\n\r\n";
        let split = 8;

        // Out-of-order tail first: must not advance the ACK.
        let seg2 = guest_tcp(
            GUEST_IP,
            HOST_IP,
            guest_port,
            port,
            guest_seq + split as u32,
            server_next,
            TCP_ACK | TCP_PSH,
            64240,
            &[],
            &req[split..],
        );
        net.handle_tx_frame(&seg2);
        let out = net.poll();
        assert_eq!(out.len(), 1);
        let p = parse_tcp_frame(&out[0]);
        assert_eq!(p.flags & TCP_ACK, TCP_ACK);
        assert_eq!(p.ack, guest_seq);
        assert!(p.payload.is_empty());

        // Head arrives, filling the gap; ACK covers the whole request.
        let seg1 = guest_tcp(
            GUEST_IP,
            HOST_IP,
            guest_port,
            port,
            guest_seq,
            server_next,
            TCP_ACK | TCP_PSH,
            64240,
            &[],
            &req[..split],
        );
        net.handle_tx_frame(&seg1);
        // Retransmitted duplicate request bytes must not corrupt state or be
        // forwarded to the host twice.
        net.handle_tx_frame(&seg1);

        let guest_next_seq = guest_seq + req.len() as u32;
        let mut received = Vec::new();
        let mut server_ack = server_next;
        let mut got_fin = false;
        let mut final_ack_seen = false;
        let mut full_acks = 0usize;
        let deadline = Instant::now() + Duration::from_secs(5);
        while (!got_fin || !final_ack_seen) && Instant::now() < deadline {
            let frames = net.poll();
            if frames.is_empty() {
                thread::sleep(Duration::from_millis(1));
                continue;
            }
            for frame in frames {
                let p = parse_tcp_frame(&frame);
                if p.flags & TCP_RST != 0 {
                    panic!("unexpected RST from backend");
                }
                if !p.payload.is_empty() {
                    assert_eq!(p.seq, server_ack);
                    received.extend_from_slice(&p.payload);
                    server_ack = server_ack.wrapping_add(p.payload.len() as u32);
                    let ackf = guest_tcp(
                        GUEST_IP,
                        HOST_IP,
                        guest_port,
                        port,
                        guest_next_seq,
                        server_ack,
                        TCP_ACK,
                        64240,
                        &[],
                        &[],
                    );
                    net.handle_tx_frame(&ackf);
                }
                if p.payload.is_empty() && p.flags == TCP_ACK {
                    if p.ack == guest_next_seq {
                        full_acks += 1;
                    }
                    if p.ack == guest_next_seq + 1 {
                        final_ack_seen = true;
                    }
                }
                if !got_fin && p.flags & TCP_FIN != 0 {
                    assert_eq!(p.seq, server_ack);
                    server_ack = server_ack.wrapping_add(1);
                    got_fin = true;
                    // ACK the server FIN and close our half in one segment.
                    let fin = guest_tcp(
                        GUEST_IP,
                        HOST_IP,
                        guest_port,
                        port,
                        guest_next_seq,
                        server_ack,
                        TCP_FIN | TCP_ACK,
                        64240,
                        &[],
                        &[],
                    );
                    net.handle_tx_frame(&fin);
                }
            }
        }

        assert!(full_acks >= 2, "missing ACK for reassembled request");
        assert!(got_fin, "never received server FIN");
        assert!(final_ack_seen, "never received final ACK for guest FIN");
        assert_eq!(
            received,
            b"HTTP/1.0 200 OK\r\nContent-Length: 5\r\n\r\nhello"
        );
        let server_req = server.join().unwrap();
        assert_eq!(server_req, req);
    }

    #[test]
    fn syn_to_closed_port_gets_rst() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mut net = UserNet::new();
        let syn = guest_tcp(
            GUEST_IP,
            HOST_IP,
            40001,
            port,
            5000,
            0,
            TCP_SYN,
            64240,
            &MSS_OPTION,
            &[],
        );
        net.handle_tx_frame(&syn);
        let frames = net.poll();
        assert_eq!(frames.len(), 1);
        let p = parse_tcp_frame(&frames[0]);
        assert_eq!(p.flags & TCP_RST, TCP_RST);
        assert_eq!(p.ack, 5001);
        assert_eq!(p.src_port, port);
        assert_eq!(p.dst_port, 40001);
    }
}
