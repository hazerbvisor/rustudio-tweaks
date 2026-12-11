//! Browser (`wasm32`) Team Create `LiveSession` driver (Option B).
//!
//! Drives sans-I/O `quinn_proto::Endpoint` / `quinn_proto::Connection` over a
//! browser `web_sys::WebSocket` connected to the dumb WS<->UDP relay
//! (`scripts/tc-udp-relay.mjs`), using our pure-Rust TLS 1.3 + QUIC v1
//! [`crate::pure_crypto`] provider, `RuppFramer`, and `ruzstd` decompression.

#![cfg(target_arch = "wasm32")]

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::task::{Context, Poll, Waker};

use bytes::BytesMut;
use rustudio_core::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{BinaryType, CloseEvent, Event, MessageEvent, WebSocket};

use crate::error::{NetError, Result};
use crate::handshake;
use crate::live::{
    initial_stream_request, reserve_seen_ids, templates, EditGate,
    InitialState, JoinStage, LiveEdit, LiveEvent, LiveSession, Outcome, BATCH_SIZE, BYTES_PER_TICK,
    EDITS_PER_TICK, MAX_FRAME_SIZE, RECENT_EDITS, REP_CONTROL,
};
use crate::matchmaker::{LiveJoinConsent, Matchmaker, PollBudget};
use crate::pure_crypto::{pure_endpoint_config, pure_provider, PureQuicClientConfig};
use crate::replicator::{packet_id, Decoder, PropValue, RepOp, Schema};
use crate::rtcio::{self, lane_tag, CH_CONTROL0, CH_PING, CH_REPLICATION, TAG_CTRL};
use crate::rupp::RuppFramer;
use crate::sessioncrypto::Hello;
use crate::transport::{build_rbx_tls_config, build_transport_config, QuicTarget};

/// Spawn the browser Team Create live session task on the JS microtask queue.
pub(crate) fn connect_web(universe: u64, place: u64, account: Option<u64>) -> Result<LiveSession> {
    if universe == 0 || place == 0 {
        return Err(NetError::Other("A universe and place are required".into()));
    }
    let (tx, events) = mpsc::channel();
    let (commands, command_rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_cancel = cancel.clone();
    let next_id = Arc::new(AtomicU64::new(0));
    let worker_id = next_id.clone();

    wasm_bindgen_futures::spawn_local(async move {
        log::info!("Team Create (web) join started (place={place}, universe={universe})");
        let result = prepare_and_run_web(
            universe,
            place,
            account,
            &tx,
            worker_cancel.clone(),
            command_rx,
            worker_id,
        )
        .await;
        if let Err(error) = result {
            if !worker_cancel.load(Ordering::Acquire) {
                log::error!("Team Create (web) worker failed (place={place}): {error}");
                let _ = tx.send(LiveEvent::Error(error.to_string()));
            }
        }
    });

    Ok(LiveSession {
        events,
        cancel,
        commands,
        next_id,
        rtt_ms: Arc::new(std::sync::atomic::AtomicU32::new(u32::MAX)),
        last_rx_wall_ms: Arc::new(AtomicU64::new(0)),
        transport_closed: Arc::new(AtomicBool::new(false)),
    })
}

fn relay_ws_url(host: IpAddr, port: u16) -> Result<String> {
    let win = web_sys::window().ok_or_else(|| NetError::Other("No browser window".into()))?;
    if let Ok(fn_val) = js_sys::Reflect::get(&win, &JsValue::from_str("__rswTcRelayUrl")) {
        if let Ok(func) = fn_val.dyn_into::<js_sys::Function>() {
            if let Ok(res) = func.call2(
                &JsValue::NULL,
                &JsValue::from_str(&host.to_string()),
                &JsValue::from(port),
            ) {
                if let Some(url) = res.as_string() {
                    if !url.is_empty() {
                        return Ok(url);
                    }
                }
            }
        }
    }
    let loc = win.location();
    let proto = loc.protocol().unwrap_or_else(|_| "http:".into());
    let ws_proto = if proto == "https:" { "wss:" } else { "ws:" };
    let loc_host = loc
        .host()
        .map_err(|_| NetError::Other("Could not determine browser host".into()))?;
    Ok(format!("{ws_proto}//{loc_host}/__tc_udp?host={host}&port={port}"))
}

// ---------------------------------------------------------------------------
// WebSocket <-> UDP binary datagram transport with non-leaking closures
// ---------------------------------------------------------------------------

#[derive(Default)]
struct WsState {
    opened: bool,
    closed: bool,
    error: Option<String>,
    incoming: VecDeque<Vec<u8>>,
    waker: Option<Waker>,
}

impl WsState {
    fn take_waker(&mut self) -> Option<Waker> {
        self.waker.take()
    }
}

struct WsUdpTransport {
    ws: WebSocket,
    state: Rc<RefCell<WsState>>,
    _onopen: Closure<dyn FnMut()>,
    _onmessage: Closure<dyn FnMut(MessageEvent)>,
    _onerror: Closure<dyn FnMut(Event)>,
    _onclose: Closure<dyn FnMut(CloseEvent)>,
}

impl WsUdpTransport {
    fn connect(host: IpAddr, port: u16) -> Result<Self> {
        let url = relay_ws_url(host, port)?;
        let ws = WebSocket::new(&url)
            .map_err(|e| NetError::Other(format!("WebSocket relay open failed: {e:?}")))?;
        ws.set_binary_type(BinaryType::Arraybuffer);

        let state = Rc::new(RefCell::new(WsState::default()));

        let st_open = state.clone();
        let onopen = Closure::<dyn FnMut()>::new(move || {
            let waker = {
                let mut st = st_open.borrow_mut();
                st.opened = true;
                st.take_waker()
            };
            if let Some(w) = waker {
                w.wake();
            }
        });
        ws.set_onopen(Some(onopen.as_ref().unchecked_ref()));

        let st_msg = state.clone();
        let onmessage = Closure::<dyn FnMut(MessageEvent)>::new(move |ev: MessageEvent| {
            if let Ok(ab) = ev.data().dyn_into::<js_sys::ArrayBuffer>() {
                let arr = js_sys::Uint8Array::new(&ab);
                let mut buf = vec![0u8; arr.length() as usize];
                arr.copy_to(&mut buf);
                let waker = {
                    let mut st = st_msg.borrow_mut();
                    st.incoming.push_back(buf);
                    st.take_waker()
                };
                if let Some(w) = waker {
                    w.wake();
                }
            }
        });
        ws.set_onmessage(Some(onmessage.as_ref().unchecked_ref()));

        let st_err = state.clone();
        let onerror = Closure::<dyn FnMut(Event)>::new(move |ev: Event| {
            // Read JS event properties BEFORE borrowing `state`, and drop the
            // RefMut BEFORE calling `w.wake()` — on iOS Safari background resume,
            // WebKit can re-enter `onclose` synchronously during JS calls.
            // Per the DOM spec, `WebSocket.onerror` dispatches a plain `Event`
            // (not `ErrorEvent`), so `ev.message` is typically `undefined`.
            let msg = js_sys::Reflect::get(&ev, &JsValue::from_str("message"))
                .ok()
                .and_then(|v| v.as_string())
                .unwrap_or_default();
            let err_text = if msg.is_empty() {
                "WebSocket UDP relay error".into()
            } else {
                format!("WebSocket UDP relay error: {msg}")
            };
            let waker = {
                let mut st = st_err.borrow_mut();
                st.error = Some(err_text);
                st.closed = true;
                st.take_waker()
            };
            if let Some(w) = waker {
                w.wake();
            }
        });
        ws.set_onerror(Some(onerror.as_ref().unchecked_ref()));

        let st_close = state.clone();
        let onclose = Closure::<dyn FnMut(CloseEvent)>::new(move |ev: CloseEvent| {
            let code = ev.code();
            let reason = ev.reason();
            let waker = {
                let mut st = st_close.borrow_mut();
                st.closed = true;
                if st.error.is_none() && code != 1000 {
                    st.error = Some(format!(
                        "WebSocket UDP relay closed (code {code} {reason})"
                    ));
                }
                st.take_waker()
            };
            if let Some(w) = waker {
                w.wake();
            }
        });
        ws.set_onclose(Some(onclose.as_ref().unchecked_ref()));

        Ok(Self {
            ws,
            state,
            _onopen: onopen,
            _onmessage: onmessage,
            _onerror: onerror,
            _onclose: onclose,
        })
    }

    fn send(&self, bytes: &[u8]) -> Result<()> {
        if self.ws.ready_state() != WebSocket::OPEN {
            return Err(NetError::Other("WebSocket UDP relay is not open".into()));
        }
        self.ws
            .send_with_u8_array(bytes)
            .map_err(|e| NetError::Other(format!("WebSocket relay send failed: {e:?}")))
    }

    fn is_closed(&self) -> bool {
        self.state.borrow().closed
    }

    fn last_error(&self) -> Option<String> {
        self.state.borrow().error.clone()
    }

    fn has_incoming(&self) -> bool {
        !self.state.borrow().incoming.is_empty()
    }

    fn drain_incoming_limit(&self, max: usize) -> Vec<Vec<u8>> {
        let mut st = self.state.borrow_mut();
        let n = st.incoming.len().min(max);
        st.incoming.drain(..n).collect()
    }

    /// Wait until the WebSocket opens, closes/errors, or `timeout` elapses.
    async fn wait_open(&self, timeout: Duration, cancel: &AtomicBool) -> Result<()> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(NetError::Other("Cancelled".into()));
            }
            {
                let st = self.state.borrow();
                if st.opened {
                    return Ok(());
                }
                if st.closed {
                    return Err(NetError::Other(
                        st.error
                            .clone()
                            .unwrap_or_else(|| "WebSocket UDP relay closed before opening".into()),
                    ));
                }
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(NetError::Other("Timed out connecting to WebSocket UDP relay".into()));
            }
            let wait_ms = (deadline - now).as_millis().min(50) as u32;
            self.wait_event_or_timeout(wait_ms.max(1)).await;
        }
    }

    /// Wait until an incoming datagram / close event arrives OR `wait_ms` elapses.
    fn wait_event_or_timeout(&self, wait_ms: u32) -> WaitEventOrTimeout {
        WaitEventOrTimeout::new(self.state.clone(), wait_ms, false)
    }

    /// Yield back to the browser macrotask queue (`setTimeout`) even when more
    /// datagrams or frames are queued, so `requestAnimationFrame` (`eframe`)
    /// can drain `LiveEvent::Batch` into the Document and free memory instead
    /// of starving the main thread during large initial Team Create bursts.
    fn yield_macrotask(&self, wait_ms: u32) -> WaitEventOrTimeout {
        WaitEventOrTimeout::new(self.state.clone(), wait_ms, true)
    }
}

impl Drop for WsUdpTransport {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onerror(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}

struct WaitEventOrTimeout {
    state: Rc<RefCell<WsState>>,
    fired: Rc<Cell<bool>>,
    timer_id: Option<i32>,
    _cb: Option<Closure<dyn FnMut()>>,
    wait_ms: u32,
    always_yield: bool,
}

impl WaitEventOrTimeout {
    fn new(state: Rc<RefCell<WsState>>, wait_ms: u32, always_yield: bool) -> Self {
        Self {
            state,
            fired: Rc::new(Cell::new(false)),
            timer_id: None,
            _cb: None,
            wait_ms,
            always_yield,
        }
    }
}

impl Future for WaitEventOrTimeout {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<()> {
        if self.fired.get() {
            return Poll::Ready(());
        }
        {
            let st = self.state.borrow();
            if st.closed || (!self.always_yield && !st.incoming.is_empty()) {
                return Poll::Ready(());
            }
        }
        self.state.borrow_mut().waker = Some(cx.waker().clone());
        if self.timer_id.is_none() {
            let fired = self.fired.clone();
            let state = self.state.clone();
            let cb = Closure::<dyn FnMut()>::new(move || {
                fired.set(true);
                let waker = state.borrow_mut().take_waker();
                if let Some(w) = waker {
                    w.wake();
                }
            });
            if let Some(win) = web_sys::window() {
                if let Ok(id) = win.set_timeout_with_callback_and_timeout_and_arguments_0(
                    cb.as_ref().unchecked_ref(),
                    self.wait_ms as i32,
                ) {
                    self.timer_id = Some(id);
                    self._cb = Some(cb);
                } else {
                    return Poll::Ready(());
                }
            } else {
                return Poll::Ready(());
            }
        }
        Poll::Pending
    }
}

impl Drop for WaitEventOrTimeout {
    fn drop(&mut self) {
        if let Some(id) = self.timer_id.take() {
            if let Some(win) = web_sys::window() {
                win.clear_timeout_with_handle(id);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Per-stream buffering for sans-I/O quinn-proto streams
// ---------------------------------------------------------------------------

struct LaneReader {
    header: Option<(u8, [u8; 4])>,
    buf: Vec<u8>,
    offset: usize,
    has_more_quic: bool,
    finished: bool,
}

impl LaneReader {
    fn new() -> Self {
        Self {
            header: None,
            buf: Vec::new(),
            offset: 0,
            has_more_quic: false,
            finished: false,
        }
    }

    fn is_primary(&self) -> bool {
        self.header == Some((CH_REPLICATION, lane_tag(1)))
    }

    fn is_large_rep(&self) -> bool {
        self.header == Some((CH_REPLICATION, lane_tag(12)))
    }

    fn is_rep_ctrl(&self) -> bool {
        self.header == Some((CH_REPLICATION, TAG_CTRL))
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.offset..]
    }

    fn has_buffered(&self) -> bool {
        self.offset < self.buf.len()
    }

    fn consume(&mut self, n: usize) {
        self.offset = (self.offset + n).min(self.buf.len());
        if self.offset == self.buf.len() {
            self.buf.clear();
            self.offset = 0;
            if self.buf.capacity() > 262_144 {
                self.buf.shrink_to(65_536);
            }
        } else if self.offset >= 65_536 && self.offset * 2 >= self.buf.len() {
            self.buf.drain(..self.offset);
            self.offset = 0;
        }
    }

    fn push_bytes(&mut self, data: &[u8]) {
        if self.offset == self.buf.len() {
            self.buf.clear();
            self.offset = 0;
        }
        self.buf.extend_from_slice(data);
    }

    /// Pop complete `rbx-rtcio` frames once the 7-byte lane header is parsed.
    fn next_frame(&mut self) -> Result<Option<Vec<u8>>> {
        if self.header.is_none() {
            let unread = self.unread();
            if unread.len() < 7 {
                return Ok(None);
            }
            if unread[0] != 6 || unread[1] != 1 {
                return Err(NetError::Other("Invalid rbx-rtcio stream header".into()));
            }
            self.header = Some((unread[2], [unread[3], unread[4], unread[5], unread[6]]));
            self.consume(7);
        }
        let unread = self.unread();
        if unread.len() < 4 {
            return Ok(None);
        }
        let word = u32::from_be_bytes([unread[0], unread[1], unread[2], unread[3]]);
        let size = (word & 0x7fff_ffff) as usize;
        if word & 0x8000_0000 == 0 || size > MAX_FRAME_SIZE {
            return Err(NetError::Other(
                "The server sent an unsupported replication frame".into(),
            ));
        }
        if unread.len() < 4 + size {
            return Ok(None);
        }
        let frame = unread[4..4 + size].to_vec();
        self.consume(4 + size);
        rtcio::BYTES_RECEIVED.fetch_add(size as u64 + 4, Ordering::Relaxed);
        Ok(Some(frame))
    }
}

fn open_lane(
    conn: &mut quinn_proto::Connection,
    writers: &mut HashMap<quinn_proto::StreamId, VecDeque<u8>>,
    channel: u8,
    tag: [u8; 4],
) -> Result<quinn_proto::StreamId> {
    let id = conn
        .streams()
        .open(quinn_proto::Dir::Uni)
        .ok_or_else(|| NetError::Other("Could not open unidirectional QUIC stream".into()))?;
    let mut q = VecDeque::new();
    q.extend(rtcio::lane_header(channel, tag));
    writers.insert(id, q);
    Ok(id)
}

fn enqueue_msg(
    writers: &mut HashMap<quinn_proto::StreamId, VecDeque<u8>>,
    id: quinn_proto::StreamId,
    msg: &[u8],
) {
    rtcio::BYTES_SENT.fetch_add(msg.len() as u64 + 4, Ordering::Relaxed);
    if let Some(q) = writers.get_mut(&id) {
        q.extend(rtcio::frame(msg));
    }
}

fn flush_writers(
    conn: &mut quinn_proto::Connection,
    writers: &mut HashMap<quinn_proto::StreamId, VecDeque<u8>>,
) -> Result<()> {
    let ids: Vec<quinn_proto::StreamId> = writers.keys().copied().collect();
    for id in ids {
        let Some(q) = writers.get_mut(&id) else {
            continue;
        };
        while !q.is_empty() {
            let (front, _) = q.as_slices();
            let chunk = if front.is_empty() {
                q.make_contiguous();
                q.as_slices().0
            } else {
                front
            };
            match conn.send_stream(id).write(chunk) {
                Ok(0) => break,
                Ok(n) => {
                    q.drain(..n);
                }
                Err(quinn_proto::WriteError::Blocked) => break,
                Err(e) => {
                    return Err(NetError::Other(format!("QUIC stream write failed: {e}")));
                }
            }
        }
    }
    Ok(())
}

fn flush_transmits(
    now: Instant,
    conn: &mut quinn_proto::Connection,
    rupp: &mut RuppFramer,
    ws: &WsUdpTransport,
    tx_buf: &mut Vec<u8>,
) -> Result<()> {
    loop {
        tx_buf.clear();
        let Some(t) = conn.poll_transmit(now, 1, tx_buf) else {
            break;
        };
        let seg = t.segment_size.unwrap_or(t.size).max(1);
        for chunk in tx_buf[..t.size].chunks(seg) {
            let wrapped = rupp.wrap(chunk);
            ws.send(&wrapped)?;
        }
    }
    Ok(())
}

fn pump_endpoint_events(
    endpoint: &mut quinn_proto::Endpoint,
    ch: quinn_proto::ConnectionHandle,
    conn: &mut quinn_proto::Connection,
) {
    while let Some(ev) = conn.poll_endpoint_events() {
        if let Some(ce) = endpoint.handle_event(ch, ev) {
            conn.handle_event(ce);
        }
    }
}

fn handle_incoming_datagrams(
    now: Instant,
    ws: &WsUdpTransport,
    rupp: &mut RuppFramer,
    target_relay: std::net::SocketAddr,
    endpoint: &mut quinn_proto::Endpoint,
    conn: &mut quinn_proto::Connection,
    resp_buf: &mut Vec<u8>,
) -> Result<()> {
    // Cap per-tick datagram ingestion so large initial Team Create bursts
    // yield back to the browser event loop and let `eframe` drain decoded
    // batches instead of spiking WASM linear memory and freezing for seconds.
    const MAX_DGRAMS_PER_TICK: usize = 256;
    for raw in ws.drain_incoming_limit(MAX_DGRAMS_PER_TICK) {
        let Some(quic_bytes) = rupp.unwrap(&raw) else {
            continue;
        };
        resp_buf.clear();
        let dgram = BytesMut::from(quic_bytes);
        if let Some(ev) = endpoint.handle(now, target_relay, None, None, dgram, resp_buf) {
            match ev {
                quinn_proto::DatagramEvent::ConnectionEvent(_, ce) => {
                    conn.handle_event(ce);
                }
                quinn_proto::DatagramEvent::Response(resp) => {
                    let wrapped = rupp.wrap(&resp_buf[..resp.size]);
                    ws.send(&wrapped)?;
                }
                quinn_proto::DatagramEvent::NewConnection(_) => {}
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Matchmaker + QUIC connect + replication event loop
// ---------------------------------------------------------------------------

async fn prepare_and_run_web(
    universe: u64,
    place: u64,
    account: Option<u64>,
    tx: &mpsc::Sender<LiveEvent>,
    cancel: Arc<AtomicBool>,
    commands: mpsc::Receiver<LiveEdit>,
    next_id: Arc<AtomicU64>,
) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Stage(JoinStage::SignIn));
    let cookie = match account {
        Some(id) => rustudio_account::session::load_account_cookie(id)
            .ok_or_else(|| NetError::Other(format!("No saved sign-in for account {id}")))?,
        None => rustudio_account::session::load_active_cookie()
            .ok_or_else(|| NetError::Other("Sign in to Roblox before joining Team Create".into()))?,
    };
    let session = rustudio_account::Session::validate_async(cookie)
        .await
        .map_err(|_| NetError::Other("Your Roblox sign-in could not be validated".into()))?;
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Identity(session.profile.id));
    let _ = tx.send(LiveEvent::Stage(JoinStage::Matchmaking));

    let joined = Matchmaker::new(&session)
        .join_with_progress_async(
            universe,
            place,
            LiveJoinConsent::user_requested_live_join(),
            PollBudget::default(),
            &cancel,
            &mut |attempt, message| {
                if attempt > 1 {
                    let _ = tx.send(LiveEvent::Waiting(attempt, message.to_string()));
                }
            },
        )
        .await
        .map_err(|error| match error {
            NetError::Http { status, .. } => {
                NetError::Other(format!("Team Create request returned HTTP {status}"))
            }
            NetError::CannotCollaborate(_) => {
                NetError::Other("This account cannot collaborate on this universe".into())
            }
            NetError::MatchmakerTimeout(detail) => NetError::MatchmakerTimeout(detail),
            other => other,
        })?;

    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }

    log::info!(
        "Team Create (web) server for place {place}: job {}",
        joined.join.game_id.as_deref().unwrap_or("unknown")
    );
    let raw: serde_json::Value = serde_json::from_str(joined.raw.expose())
        .map_err(|_| NetError::Other("Roblox returned invalid join information".into()))?;
    let targets = QuicTarget::candidates_from_join(&joined.join)
        .map_err(|_| NetError::Other("Roblox returned unsupported transport information".into()))?;
    let (sync, ticket) = templates();
    let opening = vec![
        Hello::from_client_ticket(joined.join.client_ticket.expose())
            .and_then(|hello| hello.encode())
            .map_err(|_| NetError::Other("Roblox returned an unsupported session ticket".into()))?,
        handshake::shared_string_cache_message(&[])?,
        handshake::protocol_sync(&sync, &raw),
        handshake::fresh_place_verification()?,
        handshake::submit_ticket(&ticket, &joined.join, &raw),
        vec![0x8f, 0],
    ];

    run_web(
        place,
        targets,
        opening,
        tx,
        cancel,
        commands,
        next_id,
        session.profile.id,
    )
    .await
}

struct ConnectedQuic {
    target: QuicTarget,
    ws: WsUdpTransport,
    rupp: RuppFramer,
    endpoint: quinn_proto::Endpoint,
    ch: quinn_proto::ConnectionHandle,
    conn: quinn_proto::Connection,
}

async fn connect_target_web(
    target: QuicTarget,
    timeout: Duration,
    cancel: &AtomicBool,
) -> Result<ConnectedQuic> {
    let deadline = Instant::now() + timeout;
    let ws = WsUdpTransport::connect(target.relay.ip(), target.relay.port())?;
    ws.wait_open(timeout.min(Duration::from_secs(5)), cancel)
        .await?;

    let tls = build_rbx_tls_config(target.cert_hashes().to_vec(), Arc::new(pure_provider()))?;
    let qc = PureQuicClientConfig::try_from(tls)
        .map_err(|e| NetError::Other(format!("quic tls: {e}")))?;
    let mut client_cfg = quinn_proto::ClientConfig::new(Arc::new(qc));
    client_cfg.transport_config(Arc::new(build_transport_config()));

    let ep_cfg = pure_endpoint_config()
        .map_err(|e| NetError::Other(format!("endpoint random failed: {e}")))?;
    let mut endpoint = quinn_proto::Endpoint::new(Arc::new(ep_cfg), None, true, None);
    let server_name = target.rcc.0.to_string();
    let now = Instant::now();
    let (ch, mut conn) = endpoint
        .connect(now, client_cfg, target.relay, &server_name)
        .map_err(|e| NetError::Other(format!("QUIC connect: {e}")))?;

    let mut rupp = RuppFramer::new(target.rcc, target.token());
    let mut tx_buf = Vec::with_capacity(2048);
    let mut resp_buf = Vec::with_capacity(2048);

    loop {
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        let now = Instant::now();
        if now >= deadline {
            return Err(NetError::Other("QUIC handshake timed out".into()));
        }
        if ws.is_closed() {
            return Err(NetError::Other(
                ws.last_error()
                    .unwrap_or_else(|| "WebSocket UDP relay closed during QUIC handshake".into()),
            ));
        }

        handle_incoming_datagrams(
            now,
            &ws,
            &mut rupp,
            target.relay,
            &mut endpoint,
            &mut conn,
            &mut resp_buf,
        )?;
        if conn.poll_timeout().is_some_and(|t| t <= now) {
            conn.handle_timeout(now);
        }
        pump_endpoint_events(&mut endpoint, ch, &mut conn);

        while let Some(ev) = conn.poll() {
            match ev {
                quinn_proto::Event::Connected => {
                    flush_transmits(now, &mut conn, &mut rupp, &ws, &mut tx_buf)?;
                    return Ok(ConnectedQuic {
                        target,
                        ws,
                        rupp,
                        endpoint,
                        ch,
                        conn,
                    });
                }
                quinn_proto::Event::ConnectionLost { reason } => {
                    return Err(NetError::Other(format!("QUIC handshake failed: {reason}")));
                }
                _ => {}
            }
        }

        flush_transmits(now, &mut conn, &mut rupp, &ws, &mut tx_buf)?;

        let next_wake = conn
            .poll_timeout()
            .map(|t| t.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_millis(20))
            .min(deadline.saturating_duration_since(Instant::now()))
            .min(Duration::from_millis(20));
        ws.wait_event_or_timeout(next_wake.as_millis().max(1) as u32)
            .await;
    }
}

async fn run_web(
    place: u64,
    targets: Vec<QuicTarget>,
    opening: Vec<Vec<u8>>,
    tx: &mpsc::Sender<LiveEvent>,
    cancel: Arc<AtomicBool>,
    commands: mpsc::Receiver<LiveEdit>,
    next_id: Arc<AtomicU64>,
    local_user: u64,
) -> Result<()> {
    let _ = tx.send(LiveEvent::Stage(JoinStage::Connecting));
    let total = targets.len();
    let mut connected = None;
    let mut last_err = None;
    for (idx, target) in targets.into_iter().enumerate() {
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let per_relay = if total > 1 {
            Duration::from_secs(5)
        } else {
            Duration::from_secs(15)
        };
        let relay_addr = target.relay;
        match connect_target_web(target, per_relay, &cancel).await {
            Ok(c) => {
                connected = Some(c);
                break;
            }
            Err(err) => {
                log::warn!(
                    "Team Create (web) relay {}/{total} ({relay_addr}) failed: {err}",
                    idx + 1
                );
                last_err = Some(err);
            }
        }
    }
    let ConnectedQuic {
        target,
        ws,
        mut rupp,
        mut endpoint,
        ch,
        mut conn,
    } = connected.ok_or_else(|| {
        last_err.unwrap_or_else(|| {
            NetError::Other("Could not connect to the Team Create server".into())
        })
    })?;

    if cancel.load(Ordering::Acquire) {
        conn.close(Instant::now(), 0u32.into(), bytes::Bytes::from_static(b"cancelled"));
        return Ok(());
    }

    let mut writers: HashMap<quinn_proto::StreamId, VecDeque<u8>> = HashMap::new();
    let mut readers: HashMap<quinn_proto::StreamId, LaneReader> = HashMap::new();

    // Open the exact same rbx-rtcio lanes as native `live.rs`.
    let _held0 = open_lane(&mut conn, &mut writers, CH_REPLICATION, lane_tag(0))?;
    let replication = open_lane(&mut conn, &mut writers, CH_REPLICATION, lane_tag(1))?;
    for seq in [2, 4, 7, 8, 9, 10] {
        let _ = open_lane(&mut conn, &mut writers, CH_REPLICATION, lane_tag(seq))?;
    }
    let large_rep_lane = open_lane(&mut conn, &mut writers, CH_REPLICATION, lane_tag(12))?;
    let _ = open_lane(&mut conn, &mut writers, CH_REPLICATION, lane_tag(13))?;
    let replication_control = open_lane(&mut conn, &mut writers, CH_REPLICATION, TAG_CTRL)?;
    enqueue_msg(&mut writers, replication_control, &[0, 0]);
    for (lane, stream) in [(3u32, 2u32), (5, 4), (6, 6), (11, 8)] {
        let mut msg = vec![2, CH_REPLICATION];
        msg.extend_from_slice(&lane.to_be_bytes());
        msg.extend_from_slice(&stream.to_be_bytes());
        enqueue_msg(&mut writers, replication_control, &msg);
    }
    let ping_control = open_lane(&mut conn, &mut writers, CH_PING, TAG_CTRL)?;
    enqueue_msg(&mut writers, ping_control, &[0, 0]);
    for (lane, stream) in [(2u32, 10u32), (3, 12)] {
        let mut msg = vec![2, CH_PING];
        msg.extend_from_slice(&lane.to_be_bytes());
        msg.extend_from_slice(&stream.to_be_bytes());
        enqueue_msg(&mut writers, ping_control, &msg);
    }
    let zero_control = open_lane(&mut conn, &mut writers, CH_CONTROL0, TAG_CTRL)?;
    enqueue_msg(&mut writers, zero_control, &[0, 0]);
    let ping = open_lane(&mut conn, &mut writers, CH_PING, lane_tag(1))?;

    let _ = tx.send(LiveEvent::Stage(JoinStage::Handshake));
    for message in opening {
        enqueue_msg(&mut writers, replication, &message);
    }

    let mut decoder = Decoder::new();
    let mut shared_schema: Option<Schema> = None;
    let mut seen_sync = false;
    let mut control_started = false;
    let mut ready = false;
    let mut sent_stream_request = false;
    let mut rejected_document_edit = false;
    let mut warned_terrain = false;
    let mut initial = InitialState {
        local_user,
        ..InitialState::default()
    };
    let shared_sent = Arc::new(std::sync::Mutex::new(crate::writer::SharedSent::default()));
    decoder.set_sent_shared(shared_sent.clone());
    let mut gate = EditGate::with_shared(shared_sent);
    let mut recent: VecDeque<(Instant, String)> = VecDeque::new();
    let mut last_ping = Instant::now();
    let mut dgram_ping_seq: u64 = 1;
    let mut tx_buf = Vec::with_capacity(2048);
    let mut resp_buf = Vec::with_capacity(2048);

    'session: loop {
        if cancel.load(Ordering::Acquire) {
            break;
        }
        let now = Instant::now();
        if ws.is_closed() {
            let reason = ws
                .last_error()
                .unwrap_or_else(|| "WebSocket UDP relay disconnected".into());
            let _ = tx.send(LiveEvent::Disconnected(reason));
            break;
        }

        if let Err(e) = handle_incoming_datagrams(
            now,
            &ws,
            &mut rupp,
            target.relay,
            &mut endpoint,
            &mut conn,
            &mut resp_buf,
        ) {
            let _ = tx.send(LiveEvent::Disconnected(e.to_string()));
            break;
        }

        if conn.poll_timeout().is_some_and(|t| t <= now) {
            conn.handle_timeout(now);
        }
        pump_endpoint_events(&mut endpoint, ch, &mut conn);

        let tick_start = Instant::now();
        let mut emitted_batches = false;
        let mut has_pending_work = false;
        let mut readable_streams: Vec<quinn_proto::StreamId> = readers
            .iter()
            .filter_map(|(&id, r)| (r.has_more_quic || r.has_buffered() || r.finished).then_some(id))
            .collect();
        while let Some(ev) = conn.poll() {
            match ev {
                quinn_proto::Event::ConnectionLost { reason } => {
                    let _ = tx.send(LiveEvent::Disconnected(format!(
                        "The Team Create connection ended: {reason}"
                    )));
                    break 'session;
                }
                quinn_proto::Event::Stream(quinn_proto::StreamEvent::Opened {
                    dir: quinn_proto::Dir::Uni,
                }) => {
                    while let Some(id) = conn.streams().accept(quinn_proto::Dir::Uni) {
                        readers.entry(id).or_insert_with(LaneReader::new);
                        if !readable_streams.contains(&id) {
                            readable_streams.push(id);
                        }
                    }
                }
                quinn_proto::Event::Stream(quinn_proto::StreamEvent::Readable { id }) => {
                    readers.entry(id).or_insert_with(LaneReader::new);
                    if !readable_streams.contains(&id) {
                        readable_streams.push(id);
                    }
                }
                quinn_proto::Event::DatagramReceived => {
                    while let Some(d) = conn.datagrams().recv() {
                        if let Some((_lane, _seq, payload)) = rtcio::split_datagram(&d) {
                            if let Some(ping) = crate::replicator::decode_ping_packet(payload, true) {
                                let body = crate::writer::ping_back(&ping);
                                let wire = rtcio::datagram(
                                    rtcio::DATAGRAM_LANE_REP_PING,
                                    dgram_ping_seq,
                                    &body,
                                );
                                dgram_ping_seq = dgram_ping_seq.wrapping_add(1);
                                let _ = conn.datagrams().send(wire.into(), true);
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        // Bound per-tick stream reads and frame decoding so large Team Create
        // places never freeze the browser main thread or pile hundreds of MB
        // of undrained `LiveEvent::Batch` objects in the unbounded channel.
        const MAX_QUIC_READ_PER_STREAM: usize = 256 * 1024;
        const MAX_DECODE_MS_PER_TICK: u128 = 12;

        for id in readable_streams {
            let mut stream_err = None;
            let already_finished = readers.get(&id).is_some_and(|r| r.finished);
            if !already_finished {
                let mut read_bytes = 0usize;
                let mut hit_read_cap = false;
                let mut stream_ended = false;
                {
                    let mut rs = conn.recv_stream(id);
                    if let Ok(mut chunks) = rs.read(true) {
                        loop {
                            if read_bytes >= MAX_QUIC_READ_PER_STREAM {
                                hit_read_cap = true;
                                break;
                            }
                            match chunks.next(65536) {
                                Ok(Some(ch)) => {
                                    read_bytes += ch.bytes.len();
                                    if let Some(reader) = readers.get_mut(&id) {
                                        reader.push_bytes(&ch.bytes);
                                    }
                                }
                                Ok(None) => {
                                    stream_ended = true;
                                    break;
                                }
                                Err(quinn_proto::ReadError::Blocked) => break,
                                Err(e) => {
                                    stream_err = Some(e.to_string());
                                    break;
                                }
                            }
                        }
                        let _ = chunks.finalize();
                    };
                }
                if let Some(reader) = readers.get_mut(&id) {
                    reader.has_more_quic = hit_read_cap;
                    if stream_ended {
                        reader.finished = true;
                    }
                }
                if hit_read_cap {
                    has_pending_work = true;
                }
            }

            let mut frame_err = None;
            let mut decoded_this_stream = 0usize;
            loop {
                let (next, is_primary, is_large_rep, is_rep_ctrl, finished) = match readers.get_mut(&id) {
                    Some(reader) => {
                        let res = reader.next_frame();
                        let is_p = reader.is_primary();
                        let is_lr = reader.is_large_rep();
                        let is_ctrl = reader.is_rep_ctrl();
                        let fin = reader.finished;
                        (res, is_p, is_lr, is_ctrl, fin)
                    }
                    None => break,
                };
                let frame = match next {
                    Ok(Some(f)) => f,
                    Ok(None) => {
                        if is_primary && finished {
                            let _ = tx.send(LiveEvent::Disconnected(
                                "The replication stream ended".into(),
                            ));
                            break 'session;
                        }
                        break;
                    }
                    Err(e) => {
                        frame_err = Some(e);
                        break;
                    }
                };
                if !is_primary {
                    if is_large_rep && !frame.is_empty() {
                        let frame = if frame[0] == packet_id::COMPRESSED {
                            match crate::replicator::decompress_packet(&frame[1..]) {
                                Ok(inner) if !inner.is_empty() => inner,
                                _ => continue,
                            }
                        } else {
                            frame
                        };
                        if let Some((channel_id, frame_id)) =
                            crate::replicator::decode_large_replicator_frame_end(frame[0], &frame[1..])
                        {
                            let ack = crate::writer::large_replicator_ack(channel_id, frame_id);
                            enqueue_msg(&mut writers, large_rep_lane, &ack);
                        }
                        if matches!(frame[0], packet_id::SOLID_MESH | packet_id::LARGE_REPLICATOR_PULL) {
                            let prev_errors = decoder.errors.len();
                            let ops = decoder.decode_frame(frame[0], &frame[1..]);
                            if decoder.errors.len() != prev_errors {
                                decoder.errors.truncate(prev_errors);
                            }
                            if !ops.is_empty() {
                                emitted_batches = true;
                                let _ = tx.send(LiveEvent::Batch(ops));
                            }
                        }
                    } else if is_rep_ctrl && frame.first() == Some(&0x01) {
                        let hex: String = frame.iter().take(24).map(|b| format!("{b:02x}")).collect();
                        log::warn!(
                            "Team Create (web) control stream notice (place={place}, len={}, head={hex})",
                            frame.len()
                        );
                    }
                    continue;
                }
                decoded_this_stream += 1;
                if !frame.is_empty() {
                    let frame = if frame[0] == packet_id::COMPRESSED {
                        match crate::replicator::decompress_packet(&frame[1..]) {
                            Ok(inner) if !inner.is_empty() && inner[0] != packet_id::COMPRESSED => {
                                inner
                            }
                            Ok(_) => {
                                log::error!(
                                    "Team Create (web) decode error (place={place}, packet=0xa9): nested or empty compressed packet"
                                );
                                let _ = tx.send(LiveEvent::Error(
                                    "Some live place data could not be decoded; the session was stopped"
                                        .into(),
                                ));
                                break 'session;
                            }
                            Err(error) => {
                                log::error!(
                                    "Team Create (web) decode error (place={place}, packet=0xa9, bytes={}): {error:?}",
                                    frame.len()
                                );
                                let _ = tx.send(LiveEvent::Error(
                                    "Some live place data could not be decoded; the session was stopped"
                                        .into(),
                                ));
                                break 'session;
                            }
                        }
                    } else {
                        frame
                    };
                    if let Some((channel_id, frame_id)) =
                        crate::replicator::decode_large_replicator_frame_end(frame[0], &frame[1..])
                    {
                        let ack = crate::writer::large_replicator_ack(channel_id, frame_id);
                        enqueue_msg(&mut writers, large_rep_lane, &ack);
                    }
                    if let Some(marker_id) =
                        crate::replicator::decode_marker_request(frame[0], &frame[1..])
                    {
                        let body = crate::writer::marker(marker_id);
                        enqueue_msg(&mut writers, replication, &body);
                    }
                    if frame[0] == packet_id::SET_GLOBALS {
                        initial.streaming = frame.get(1) == Some(&1);
                        match crate::replicator::assigned_peer_scope(&frame[1..]) {
                            Ok(scope) => {
                                next_id.store((u64::from(scope) << 32) | 1, Ordering::Release);
                            }
                            Err(_) => {
                                let _ = tx.send(LiveEvent::Notice(
                                    "Instance creation is unavailable for this server configuration"
                                        .into(),
                                ));
                            }
                        }
                    }
                    if frame[0] == packet_id::PROTOCOL_SYNC {
                        seen_sync = true;
                    }
                    initial.delivering = true;
                    let errors = decoder.errors.len();
                    let ops = decoder.decode_frame(frame[0], &frame[1..]);
                    if !decoder.skipped.is_empty() {
                        let kinds: Vec<String> = decoder
                            .skipped
                            .drain(..)
                            .map(|k| format!("{k:#04x}"))
                            .collect();
                        log::warn!(
                            "Team Create (web) skipped unknown item {} (place={place}, packet={:#04x})",
                            kinds.join(", "),
                            frame[0]
                        );
                        let _ = tx.send(LiveEvent::Notice(format!(
                            "skipped a live update rustudio can't read yet (item {}); the session continues",
                            kinds.join(", ")
                        )));
                    }
                    if decoder.errors.len() != errors {
                        if frame[0] == packet_id::TERRAIN {
                            initial.delivering = false;
                            if !warned_terrain {
                                if let Some(err) = decoder.errors.last() {
                                    log::warn!("Team Create (web) skipped unreadable terrain packet: {err}");
                                }
                                warned_terrain = true;
                            }
                            decoder.errors.truncate(errors);
                            continue;
                        }
                        let unknown_value = frame[0] != packet_id::NEW_SCHEMA
                            && decoder.errors.get(errors..).is_some_and(|es| {
                                !es.is_empty()
                                    && es.iter().all(|e| {
                                        e.contains("value type ") || e.contains("content kind ")
                                    })
                            });
                        if unknown_value {
                            let err_text = decoder.errors.last().cloned().unwrap_or_default();
                            log::warn!(
                                "Team Create (web) skipped unsupported property type: {err_text}"
                            );
                            let _ = tx.send(LiveEvent::Notice(format!(
                                "skipped a live update with an unsupported property type ({err_text})"
                            )));
                            decoder.errors.truncate(errors);
                            initial.delivering = false;
                            continue;
                        }
                        if let Some(error) = decoder.errors.last() {
                            log::error!(
                                "Team Create (web) decode error (place={place}, packet={:#04x}): {error}",
                                frame[0]
                            );
                        }
                        let _ = tx.send(LiveEvent::Error(
                            "Some live place data could not be decoded; the session was stopped"
                                .into(),
                        ));
                        break 'session;
                    }
                    if frame[0] == packet_id::NEW_SCHEMA {
                        shared_schema = decoder.schema.clone();
                    }
                    for op in &ops {
                        if let RepOp::Ping(ping) = op {
                            let body = crate::writer::ping_back(ping);
                            enqueue_msg(&mut writers, replication, &body);
                        }
                    }
                    reserve_seen_ids(&next_id, &ops);
                    let instances = ops.iter().any(|op| matches!(op, RepOp::NewInstance { .. }));
                    for op in &ops {
                        if let RepOp::NewInstance { id, class, props, .. } = op {
                            if class == "Player"
                                && props.iter().any(|(name, value)| {
                                    name == "UserId"
                                        && matches!(
                                            value,
                                            PropValue::Int(user) | PropValue::Int64(user)
                                                if *user as u64 == initial.local_user
                                        )
                                })
                                && initial.local_player.is_none_or(|prev| *id > prev)
                            {
                                initial.local_player = Some(*id);
                            }
                        }
                    }
                    let mut pending = Vec::with_capacity(BATCH_SIZE);
                    for op in ops {
                        pending.push(op);
                        if pending.len() == BATCH_SIZE {
                            emitted_batches = true;
                            let _ = tx.send(LiveEvent::Batch(std::mem::replace(
                                &mut pending,
                                Vec::with_capacity(BATCH_SIZE),
                            )));
                        }
                    }
                    if !pending.is_empty() {
                        emitted_batches = true;
                        let _ = tx.send(LiveEvent::Batch(pending));
                    }
                    initial.schema |= decoder.schema.is_some();
                    initial.marker |= frame[0] == packet_id::MARKER;
                    if instances || (decoder.initial_data_complete && !initial.initial_data_complete) {
                        initial.last_batch = Some(Instant::now());
                    }
                    if instances && initial.streaming && initial.initial_data_complete {
                        initial.streamed_since_quota += 1;
                    }
                    initial.instances |= instances;
                    initial.initial_data_complete = decoder.initial_data_complete;
                    initial.delivering = false;
                }
                if tick_start.elapsed().as_millis() >= MAX_DECODE_MS_PER_TICK
                    || decoded_this_stream >= 8
                {
                    if readers.get(&id).is_some_and(|r| r.has_buffered() || r.has_more_quic || r.finished) {
                        has_pending_work = true;
                    }
                    break;
                }
            }

            let is_primary = readers.get(&id).is_some_and(|r| r.is_primary());
            if is_primary {
                if let Some(e) = frame_err {
                    let _ = tx.send(LiveEvent::Disconnected(e.to_string()));
                    break 'session;
                }
                if let Some(e) = stream_err {
                    let _ = tx.send(LiveEvent::Disconnected(format!(
                        "The replication stream ended: {e}"
                    )));
                    break 'session;
                }
            }
        }

        if seen_sync {
            seen_sync = false;
            enqueue_msg(&mut writers, replication, &REP_CONTROL);
            control_started = true;
        }
        if !sent_stream_request && initial.streaming && initial.initial_data_complete {
            if let Some(player) = initial.local_player {
                if let Some(schema) = shared_schema.as_ref() {
                    match initial_stream_request(schema, player) {
                        Ok(frame) => {
                            enqueue_msg(&mut writers, replication, &frame);
                            log::info!(
                                "Team Create (web) requested initial terrain streaming (place={place})"
                            );
                        }
                        Err(e) => {
                            log::warn!("Team Create (web) initial streaming request: {e}");
                        }
                    }
                }
                sent_stream_request = true;
            }
        }
        // Dynamically replenish 0x1c StreamQuotaItem as streamed batches arrive
        // so places with >10,000 streamed instances never stall on Web.
        if sent_stream_request && initial.streaming && initial.streamed_since_quota >= 64 {
            initial.streamed_since_quota = 0;
            enqueue_msg(
                &mut writers,
                replication,
                &crate::writer::stream_quota(4_000, i16::MAX),
            );
        }

        let mut written = 0;
        for _ in 0..EDITS_PER_TICK {
            if written >= BYTES_PER_TICK {
                break;
            }
            let Ok(edit) = commands.try_recv() else {
                break;
            };
            if rejected_document_edit
                && matches!(
                    &edit,
                    LiveEdit::Event { class, name, .. }
                        if class == "TeamCreatePublishService"
                            && name == "TeamCreatePlaceUploadRequest"
                )
            {
                let _ = tx.send(LiveEvent::EditRejected(
                    "Save blocked because a local edit could not be synchronized; retain a local copy and reopen the live place".into(),
                ));
                continue;
            }
            let what = edit.describe();
            gate.set_terrain_streaming(initial.streaming);
            let outcomes = gate.encode(shared_schema.as_ref(), edit);
            for outcome in outcomes {
                match outcome {
                    Outcome::Frame(frame) => {
                        written += frame.len();
                        if recent.len() == RECENT_EDITS {
                            recent.pop_front();
                        }
                        recent.push_back((Instant::now(), format!("{what} ({} bytes)", frame.len())));
                        enqueue_msg(&mut writers, replication, &frame);
                    }
                    Outcome::Failed { id, error } => {
                        rejected_document_edit = true;
                        let _ = tx.send(LiveEvent::EditFailed { id, error });
                    }
                    Outcome::Skipped { id, name, reason } => {
                        let _ = tx.send(LiveEvent::PropertySkipped { id, name, reason });
                    }
                    Outcome::Notice(message) => {
                        let _ = tx.send(LiveEvent::Notice(message));
                    }
                }
            }
        }

        if last_ping.elapsed() >= Duration::from_secs(1) {
            let timestamp = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_micros() as u64;
            enqueue_msg(&mut writers, ping, &rtcio::ping_message(timestamp));
            if control_started {
                enqueue_msg(&mut writers, replication, &REP_CONTROL);
            }
            last_ping = Instant::now();
        }

        if !ready && initial.can_finish(Instant::now()) {
            let _ = tx.send(LiveEvent::Ready);
            ready = true;
        }

        if let Err(e) = flush_writers(&mut conn, &mut writers) {
            let _ = tx.send(LiveEvent::Disconnected(e.to_string()));
            break;
        }
        pump_endpoint_events(&mut endpoint, ch, &mut conn);
        if let Err(e) = flush_transmits(Instant::now(), &mut conn, &mut rupp, &ws, &mut tx_buf) {
            let _ = tx.send(LiveEvent::Disconnected(e.to_string()));
            break;
        }

        if emitted_batches || has_pending_work || ws.has_incoming() {
            // Yield via a real macrotask (`setTimeout(0)`) so the browser can
            // paint a frame and `eframe` can drain `LiveEvent::Batch` into the
            // Document (freeing decoded `RepOp` buffers before the next chunk).
            ws.yield_macrotask(0).await;
        } else {
            let wait_ms = conn
                .poll_timeout()
                .map(|t| t.saturating_duration_since(Instant::now()))
                .unwrap_or(Duration::from_millis(20))
                .min(Duration::from_millis(20))
                .as_millis()
                .max(1) as u32;
            ws.wait_event_or_timeout(wait_ms).await;
        }
    }

    if !cancel.load(Ordering::Acquire) && !recent.is_empty() {
        log::warn!(
            "Team Create (web) session ended (place={place}); last {} edit(s):",
            recent.len()
        );
        for (at, what) in &recent {
            log::warn!("  {:.1}s before end: {what}", at.elapsed().as_secs_f32());
        }
    }
    conn.close(
        Instant::now(),
        0u32.into(),
        bytes::Bytes::from_static(b"editor closed session"),
    );
    let _ = flush_transmits(Instant::now(), &mut conn, &mut rupp, &ws, &mut tx_buf);
    Ok(())
}
