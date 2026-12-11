//! End-to-end Option B integration test:
//!
//!   `quinn-proto` client (pure-Rust `pure_crypto::pure_provider()`, patched TLS 1.3 `0xff00`,
//!   `PinnedCert`, ALPN `rbx-rtcio`, `RuppFramer`)
//!     <-> RFC 6455 WebSocket binary frames
//!     <-> `scripts/tc-udp-relay.mjs` (dumb Node `dgram` WS<->UDP relay, zero QUIC awareness)
//!     <-> real loopback UDP socket
//!     <-> mock UDMUX (verifies RUPP join token, rotates to relay TT token type 2)
//!     <-> `quinn-proto` QUIC v1 server backed by native `ring` TLS 1.3!

#![cfg(not(target_arch = "wasm32"))]

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use rustudio_net::pure_crypto::{
    make_test_ed25519_cert, pure_endpoint_config, pure_provider, sha256, PureHandshakeTokenKey,
    PureQuicClientConfig, PureQuicServerConfig,
};
use rustudio_net::rtcio;
use rustudio_net::rupp::{self, RuppFramer};
use rustudio_net::transport::{build_rbx_tls_config, build_transport_config, ALPN};

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Minimal RFC 6455 WebSocket client over a non-blocking `TcpStream` (binary frames only).
struct MiniWsClient {
    stream: TcpStream,
    rx_buf: Vec<u8>,
}

impl MiniWsClient {
    fn connect(addr: SocketAddr, path_and_query: &str) -> Self {
        let mut stream = TcpStream::connect(addr).expect("connect to relay");
        stream.set_nodelay(true).unwrap();
        let req = format!(
            "GET {path_and_query} HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\r\n"
        );
        stream.write_all(req.as_bytes()).unwrap();
        let mut hdr = Vec::new();
        let mut byte = [0u8; 1];
        while !hdr.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            hdr.push(byte[0]);
        }
        let hdr_str = String::from_utf8_lossy(&hdr);
        assert!(
            hdr_str.starts_with("HTTP/1.1 101"),
            "relay rejected WS upgrade: {hdr_str}"
        );
        stream.set_nonblocking(true).unwrap();
        Self {
            stream,
            rx_buf: Vec::new(),
        }
    }

    fn send_binary(&mut self, payload: &[u8]) {
        let mask = [0x12u8, 0x34, 0x56, 0x78];
        let mut frame = Vec::with_capacity(14 + payload.len());
        frame.push(0x82); // FIN + Binary
        if payload.len() < 126 {
            frame.push(0x80 | (payload.len() as u8));
        } else if payload.len() <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(payload.len() as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(payload.len() as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream.set_nonblocking(false).unwrap();
        self.stream.write_all(&frame).unwrap();
        self.stream.set_nonblocking(true).unwrap();
    }

    fn try_recv_binary(&mut self) -> Vec<Vec<u8>> {
        let mut tmp = [0u8; 4096];
        loop {
            match self.stream.read(&mut tmp) {
                Ok(0) => break,
                Ok(n) => self.rx_buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("WS read error: {e}"),
            }
        }
        let mut out = Vec::new();
        while self.rx_buf.len() >= 2 {
            let opcode = self.rx_buf[0] & 0x0f;
            let masked = (self.rx_buf[1] & 0x80) != 0;
            let mut len = (self.rx_buf[1] & 0x7f) as usize;
            let mut off = 2;
            if len == 126 {
                if self.rx_buf.len() < 4 {
                    break;
                }
                len = u16::from_be_bytes([self.rx_buf[2], self.rx_buf[3]]) as usize;
                off = 4;
            } else if len == 127 {
                if self.rx_buf.len() < 10 {
                    break;
                }
                len = u64::from_be_bytes(self.rx_buf[2..10].try_into().unwrap()) as usize;
                off = 10;
            }
            let need = off + if masked { 4 } else { 0 } + len;
            if self.rx_buf.len() < need {
                break;
            }
            let payload = self.rx_buf[off + if masked { 4 } else { 0 }..need].to_vec();
            self.rx_buf.drain(..need);
            if opcode == 0x2 {
                out.push(payload);
            }
        }
        out
    }
}

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn build_relay_rupp_header(token: &[u8; 16]) -> Vec<u8> {
    let mut h = Vec::with_capacity(23);
    h.extend_from_slice(&[1, 0, 0, 23, rupp::TLV_TOKEN, 17, rupp::TOKEN_TYPE_RELAY]);
    h.extend_from_slice(token);
    h
}

#[test]
fn pure_rust_quic_over_node_tc_udp_relay_end_to_end() {
    let relay_script = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("scripts")
        .join("tc-udp-relay.mjs");
    assert!(relay_script.exists(), "missing {}", relay_script.display());

    // 1. Spawn the standalone dumb Node WS<->UDP relay on an ephemeral loopback port.
    let ws_port = free_tcp_port();
    let child = match Command::new("node")
        .arg(&relay_script)
        .arg("--host")
        .arg("127.0.0.1")
        .arg("--port")
        .arg(ws_port.to_string())
        .arg("--allow-loopback")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping pure_rust_quic_over_node_tc_udp_relay_end_to_end: `node` not in PATH");
            return;
        }
        Err(e) => panic!("spawn node scripts/tc-udp-relay.mjs: {e}"),
    };
    let _relay_guard = ChildGuard(child);

    // Wait for TCP listen readiness.
    let ws_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), ws_port);
    let ready_deadline = Instant::now() + Duration::from_secs(5);
    while TcpStream::connect(ws_addr).is_err() {
        assert!(Instant::now() < ready_deadline, "tc-udp-relay did not start in time");
        std::thread::sleep(Duration::from_millis(25));
    }

    // 2. Bind real UDP socket acting as mock UDMUX + ring-backed QUIC v1 server.
    let server_udp = UdpSocket::bind("127.0.0.1:0").unwrap();
    server_udp.set_nonblocking(true).unwrap();
    let server_udp_addr = server_udp.local_addr().unwrap();

    let (cert, key) = make_test_ed25519_cert();
    let cert_hash = sha256(cert.as_ref());

    // Server uses native `ring` provider (proving pure_crypto client <-> ring server interop!).
    let mut server_tls = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_protocol_versions(&[&rustls::version::TLS13])
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    server_tls.alpn_protocols = vec![ALPN.to_vec()];
    let server_crypto = Arc::new(PureQuicServerConfig::try_from(Arc::new(server_tls)).unwrap());
    let server_cfg = quinn_proto::ServerConfig::new(
        server_crypto,
        Arc::new(PureHandshakeTokenKey([0x99; 32])),
    );
    let mut server_ep = quinn_proto::Endpoint::new(
        Arc::new(pure_endpoint_config().unwrap()),
        Some(Arc::new(server_cfg)),
        true,
        None,
    );

    // 3. Client uses our pure-Rust provider + 0xff00 capability extension + PinnedCert + RuppFramer.
    let client_tls =
        build_rbx_tls_config(vec![cert_hash], Arc::new(pure_provider())).unwrap();
    let client_crypto = Arc::new(PureQuicClientConfig::try_from(client_tls).unwrap());
    let mut client_cfg = quinn_proto::ClientConfig::new(client_crypto);
    client_cfg.transport_config(Arc::new(build_transport_config()));
    let mut client_ep = quinn_proto::Endpoint::new(
        Arc::new(pure_endpoint_config().unwrap()),
        None,
        true,
        None,
    );

    let join_token = [0x11u8; 16];
    let rotated_token = [0x22u8; 16];
    let rcc = (Ipv4Addr::new(10, 26, 5, 150), server_udp_addr.port());
    let mut client_rupp = RuppFramer::new(rcc, Some(join_token));

    // 4. Connect client to the dumb Node WS<->UDP relay targeting `server_udp_addr`.
    let mut ws = MiniWsClient::connect(
        ws_addr,
        &format!("/__tc_udp?host=127.0.0.1&port={}", server_udp_addr.port()),
    );

    let (client_ch, mut client_conn) = client_ep
        .connect(Instant::now(), client_cfg, server_udp_addr, "10.26.5.150")
        .unwrap();
    let mut server_conn: Option<(quinn_proto::ConnectionHandle, quinn_proto::Connection)> = None;
    let mut relay_peer_addr: Option<SocketAddr> = None;

    let mut client_connected = false;
    let mut server_connected = false;
    let mut client_sent = false;
    let mut server_received = Vec::new();
    let mut server_replied = false;
    let mut client_received = Vec::new();
    let mut tx_buf = Vec::with_capacity(2048);
    let mut udp_rx = [0u8; 2048];
    let mut server_saw_rotated_token = false;

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let now = Instant::now();

        // Client -> WS -> Node relay -> UDP server
        while let Some(t) = client_conn.poll_transmit(now, 1, &mut tx_buf) {
            let wrapped = client_rupp.wrap(&tx_buf[..t.size]);
            tx_buf.clear();
            ws.send_binary(&wrapped);
        }

        // UDP server receives RUPP-wrapped datagrams from the Node relay.
        while let Ok((n, from)) = server_udp.recv_from(&mut udp_rx) {
            relay_peer_addr = Some(from);
            let wire = &udp_rx[..n];
            let (hl, tok) = rupp::parse_header(wire).expect("valid RUPP client header");
            if tok == Some((rupp::TOKEN_TYPE_RELAY, rotated_token)) {
                server_saw_rotated_token = true;
            }
            let dgram = BytesMut::from(&wire[hl..]);
            if let Some(ev) = server_ep.handle(now, from, None, None, dgram, &mut tx_buf) {
                match ev {
                    quinn_proto::DatagramEvent::NewConnection(incoming) => {
                        let (ch, conn) = server_ep.accept(incoming, now, &mut tx_buf, None).unwrap();
                        server_conn = Some((ch, conn));
                    }
                    quinn_proto::DatagramEvent::ConnectionEvent(_, ce) => {
                        if let Some((_, sc)) = server_conn.as_mut() {
                            sc.handle_event(ce);
                        }
                    }
                    quinn_proto::DatagramEvent::Response(resp) => {
                        let mut out = build_relay_rupp_header(&rotated_token);
                        out.extend_from_slice(&tx_buf[..resp.size]);
                        tx_buf.clear();
                        server_udp.send_to(&out, from).unwrap();
                    }
                }
            }
        }

        // Server QUIC state machine -> UDP -> Node relay -> WS -> Client
        if let Some((sch, sc)) = server_conn.as_mut() {
            if sc.poll_timeout().is_some_and(|t| t <= now) {
                sc.handle_timeout(now);
            }
            while let Some(ev) = sc.poll_endpoint_events() {
                if let Some(ce) = server_ep.handle_event(*sch, ev) {
                    sc.handle_event(ce);
                }
            }
            while let Some(ev) = sc.poll() {
                match ev {
                    quinn_proto::Event::Connected => server_connected = true,
                    quinn_proto::Event::Stream(quinn_proto::StreamEvent::Opened {
                        dir: quinn_proto::Dir::Uni,
                    })
                    | quinn_proto::Event::Stream(quinn_proto::StreamEvent::Readable { .. }) => {
                        while let Some(id) = sc.streams().accept(quinn_proto::Dir::Uni) {
                            let mut s = sc.recv_stream(id);
                            if let Ok(mut chunks) = s.read(true) {
                                while let Ok(Some(ch)) = chunks.next(4096) {
                                    server_received.extend_from_slice(&ch.bytes);
                                }
                                let _ = chunks.finalize();
                            };
                        }
                    }
                    _ => {}
                }
            }
            if server_connected && !server_received.is_empty() && !server_replied {
                let sid = sc.streams().open(quinn_proto::Dir::Uni).unwrap();
                let mut s = sc.send_stream(sid);
                let mut reply = rtcio::lane_header(rtcio::CH_REPLICATION, rtcio::lane_tag(1)).to_vec();
                reply.extend_from_slice(&rtcio::frame(b"server-ack-over-relay"));
                s.write(&reply).unwrap();
                s.finish().unwrap();
                server_replied = true;
            }
            while let Some(t) = sc.poll_transmit(now, 1, &mut tx_buf) {
                let mut out = build_relay_rupp_header(&rotated_token);
                out.extend_from_slice(&tx_buf[..t.size]);
                tx_buf.clear();
                server_udp.send_to(&out, relay_peer_addr.unwrap()).unwrap();
            }
        }

        // Client receives RUPP-wrapped datagrams from Node relay over WS.
        for wire in ws.try_recv_binary() {
            let quic_bytes = client_rupp.unwrap(&wire).expect("valid RUPP relay header");
            let dgram = BytesMut::from(quic_bytes);
            if let Some(quinn_proto::DatagramEvent::ConnectionEvent(_, ce)) =
                client_ep.handle(now, server_udp_addr, None, None, dgram, &mut tx_buf)
            {
                client_conn.handle_event(ce);
            }
        }
        if client_conn.poll_timeout().is_some_and(|t| t <= now) {
            client_conn.handle_timeout(now);
        }
        while let Some(ev) = client_conn.poll_endpoint_events() {
            if let Some(ce) = client_ep.handle_event(client_ch, ev) {
                client_conn.handle_event(ce);
            }
        }
        while let Some(ev) = client_conn.poll() {
            match ev {
                quinn_proto::Event::Connected => client_connected = true,
                quinn_proto::Event::Stream(quinn_proto::StreamEvent::Opened {
                    dir: quinn_proto::Dir::Uni,
                })
                | quinn_proto::Event::Stream(quinn_proto::StreamEvent::Readable { .. }) => {
                    while let Some(id) = client_conn.streams().accept(quinn_proto::Dir::Uni) {
                        let mut s = client_conn.recv_stream(id);
                        if let Ok(mut chunks) = s.read(true) {
                            while let Ok(Some(ch)) = chunks.next(4096) {
                                client_received.extend_from_slice(&ch.bytes);
                            }
                            let _ = chunks.finalize();
                        };
                    }
                }
                _ => {}
            }
        }

        if client_connected && !client_sent {
            let sid = client_conn.streams().open(quinn_proto::Dir::Uni).unwrap();
            let mut s = client_conn.send_stream(sid);
            let mut msg = rtcio::lane_header(rtcio::CH_REPLICATION, rtcio::lane_tag(1)).to_vec();
            msg.extend_from_slice(&rtcio::frame(b"client-hello-over-ws-udp-relay"));
            s.write(&msg).unwrap();
            s.finish().unwrap();
            client_sent = true;
        }

        if !client_received.is_empty() && server_saw_rotated_token {
            break;
        }
        std::thread::sleep(Duration::from_millis(2));
    }

    assert!(client_connected, "client failed to complete QUIC handshake over WS<->UDP relay");
    assert!(server_connected, "server failed to complete QUIC handshake over WS<->UDP relay");
    assert!(client_rupp.token_switches >= 1, "RUPP client should switch to rotated relay TT token");
    assert!(server_saw_rotated_token, "server should observe client echoing rotated TT token");
    assert_eq!(
        server_received,
        [
            &rtcio::lane_header(rtcio::CH_REPLICATION, rtcio::lane_tag(1))[..],
            &rtcio::frame(b"client-hello-over-ws-udp-relay"),
        ]
        .concat()
    );
    assert_eq!(
        client_received,
        [
            &rtcio::lane_header(rtcio::CH_REPLICATION, rtcio::lane_tag(1))[..],
            &rtcio::frame(b"server-ack-over-relay"),
        ]
        .concat()
    );
}
