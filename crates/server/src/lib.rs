//! Brings two devices together and passes on what they cannot send directly.
//! Everything is in memory only. File names and contents pass through encrypted,
//! and codes, addresses and passes never go into a log.
use anyhow::Result;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, header};
use axum::response::{Html, IntoResponse, Response};
use axum::{Router, routing::get};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::net::UdpSocket;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::{interval, timeout};
use wyrmdrop_core::random;
use wyrmdrop_core::secure::FRAME;
use wyrmdrop_core::wire::{ALIVE, LEASE, TEXT, ToDevice, ToServer};

/// Wrong tries of one source in a minute.
const TRIES: usize = 5;
/// Open transfers. Each costs a few megabytes at most.
const MOST: usize = 500;
/// Texts of one device in a minute. Files are not texts.
const TALK: u32 = 120;

#[derive(Clone)]
pub struct Settings {
    /// Needed for sending. Receiving only needs a code.
    pub access: String,
    pub code_life: Duration,
    pub lease: Duration,
    /// Trust the address the proxy tells.
    pub proxy: bool,
    /// UDP port that tells devices their own address. None: relay only.
    pub mirror: Option<u16>,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            access: String::new(),
            code_life: Duration::from_secs(300),
            lease: LEASE,
            proxy: false,
            mirror: None,
        }
    }
}
enum Out {
    Text(ToDevice),
    Frame(axum::body::Bytes),
}
struct Seat {
    line: u64,
    out: Sender<Out>,
}
struct Transfer {
    /// Sender and receiver.
    seats: [Option<Seat>; 2],
    gone: [Instant; 2],
    /// Open until somebody has used the code.
    place: Option<(u16, Instant)>,
    round: u8,
}
#[derive(Default)]
struct Rooms {
    transfers: HashMap<u64, Transfer>,
    places: HashMap<u16, u64>,
    /// Only sums of the passes.
    passes: HashMap<[u8; 32], (u64, usize)>,
    wrong: HashMap<IpAddr, VecDeque<Instant>>,
    next: u64,
}
type At = (u64, usize, u64);
struct Shared {
    set: Settings,
    rooms: Mutex<Rooms>,
}
/// A whole IPv6 network belongs to one household.
fn source(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(a) => {
            let s = a.segments();
            Ipv6Addr::new(s[0], s[1], s[2], s[3], 0, 0, 0, 0).into()
        }
        a => a,
    }
}
fn sum(s: &str) -> [u8; 32] {
    Sha256::digest(s).into()
}
impl Rooms {
    fn slow(&mut self, ip: IpAddr) -> Result<(), &'static str> {
        let w = self.wrong.entry(source(ip)).or_default();
        while w
            .front()
            .is_some_and(|t| t.elapsed() >= Duration::from_secs(60))
        {
            w.pop_front();
        }
        if w.len() >= TRIES {
            return Err("Zu viele Versuche. Warte eine Minute.");
        }
        Ok(())
    }
    fn missed(&mut self, ip: IpAddr) {
        self.wrong
            .entry(source(ip))
            .or_default()
            .push_back(Instant::now())
    }
    fn pass(&mut self, id: u64, who: usize) -> Result<String, &'static str> {
        let pass = hex::encode(random::<32>().map_err(|_| BUSY)?);
        self.passes.insert(sum(&pass), (id, who));
        Ok(pass)
    }
    fn sit(&mut self, id: u64, who: usize, out: Sender<Out>) -> At {
        self.next += 1;
        let line = self.next;
        if let Some(t) = self.transfers.get_mut(&id) {
            t.seats[who] = Some(Seat { line, out });
        }
        (id, who, line)
    }
    /// Starts a new round if both are there.
    fn pair(&mut self, id: u64, port: u16) {
        let Some(t) = self.transfers.get_mut(&id) else {
            return;
        };
        if let [Some(a), Some(b)] = &t.seats {
            t.round = t.round.wrapping_add(1);
            for s in [a, b] {
                let round = t.round;
                let _ = s.out.try_send(Out::Text(ToDevice::Paired { round, port }));
            }
        }
    }
    fn end(&mut self, id: u64, why: &str, but: Option<usize>) {
        let Some(t) = self.transfers.remove(&id) else {
            return;
        };
        if let Some((p, _)) = t.place {
            self.places.remove(&p);
        }
        self.passes.retain(|_, p| p.0 != id);
        for (i, s) in t.seats.iter().enumerate() {
            if let Some(s) = s.as_ref().filter(|_| but != Some(i)) {
                let reason = why.into();
                let _ = s.out.try_send(Out::Text(ToDevice::Closed { reason }));
            }
        }
    }
    fn lost(&mut self, (id, who, line): At) {
        let Some(t) = self.transfers.get_mut(&id) else {
            return;
        };
        if t.seats[who].as_ref().is_some_and(|s| s.line == line) {
            t.seats[who] = None;
            t.gone[who] = Instant::now();
            if let Some(s) = &t.seats[1 - who] {
                let _ = s.out.try_send(Out::Text(ToDevice::Alone {}));
            }
        }
    }
}
const BUSY: &str = "Gerade nicht möglich";
const NONSENSE: &str = "Unerwartete Nachricht";
impl Shared {
    fn rooms(&self) -> MutexGuard<'_, Rooms> {
        self.rooms.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn port(&self) -> u16 {
        self.set.mirror.unwrap_or(0)
    }
    fn enter(&self, ip: IpAddr, m: ToServer, out: Sender<Out>) -> Result<At, &'static str> {
        let mut r = self.rooms();
        r.slow(ip)?;
        let now = Instant::now();
        match m {
            ToServer::Open { access } => {
                if !bool::from(sum(&access).ct_eq(&sum(&self.set.access))) {
                    r.missed(ip);
                    return Err("Das Kennwort des Servers stimmt nicht");
                }
                if r.transfers.len() >= MOST {
                    return Err(BUSY);
                }
                let place = loop {
                    let n = u16::from_le_bytes(random().map_err(|_| BUSY)?);
                    // Every place is equally likely.
                    if n < 60_000 && !r.places.contains_key(&(n % 10_000)) {
                        break n % 10_000;
                    }
                };
                r.next += 1;
                let id = r.next;
                let t = Transfer {
                    seats: [None, None],
                    gone: [now; 2],
                    place: Some((place, now + self.set.code_life)),
                    round: 0,
                };
                r.transfers.insert(id, t);
                r.places.insert(place, id);
                let pass = r.pass(id, 0)?;
                let seconds = self.set.code_life.as_secs();
                let hello = ToDevice::Opened {
                    place,
                    seconds,
                    pass,
                };
                let _ = out.try_send(Out::Text(hello));
                Ok(r.sit(id, 0, out))
            }
            ToServer::Claim { place } => {
                // Used up here, so of two at the same time only one gets it.
                let Some(id) = r.places.remove(&place) else {
                    r.missed(ip);
                    return Err("Der Code ist falsch oder abgelaufen");
                };
                if let Some(t) = r.transfers.get_mut(&id) {
                    (t.place, t.gone) = (None, [now; 2]);
                }
                let pass = r.pass(id, 1)?;
                let _ = out.try_send(Out::Text(ToDevice::Claimed { pass }));
                let at = r.sit(id, 1, out);
                r.pair(id, self.port());
                Ok(at)
            }
            ToServer::Resume { pass } => {
                let Some((id, who)) = r.passes.get(&sum(&pass)).copied() else {
                    r.missed(ip);
                    return Err("Die Übertragung gibt es nicht mehr");
                };
                let at = r.sit(id, who, out);
                r.pair(id, self.port());
                Ok(at)
            }
            _ => Err(NONSENSE),
        }
    }
    /// False ends the connection.
    fn hear(&self, at: At, m: ToServer) -> Result<bool, &'static str> {
        let mut r = self.rooms();
        match m {
            ToServer::Alive {} => (),
            ToServer::Again { round } => {
                if r.transfers.get(&at.0).is_some_and(|t| t.round == round) {
                    r.pair(at.0, self.port())
                }
            }
            ToServer::Leave {} => {
                r.end(at.0, "Die Gegenstelle hat beendet", Some(at.1));
                return Ok(false);
            }
            _ => return Err(NONSENSE),
        }
        Ok(true)
    }
    fn partner(&self, at: At) -> Option<Sender<Out>> {
        let r = self.rooms();
        let seat = r.transfers.get(&at.0)?.seats[1 - at.1].as_ref()?;
        Some(seat.out.clone())
    }
    fn sweep(&self) {
        let mut r = self.rooms();
        let now = Instant::now();
        let over = |t: &Transfer| match t.place {
            Some((_, until)) => (now >= until).then_some("Der Code ist abgelaufen"),
            None => {
                let away = |i: usize| t.seats[i].is_none() && now - t.gone[i] >= self.set.lease;
                (away(0) || away(1)).then_some("Die Gegenstelle ist nicht mehr da")
            }
        };
        let ended: Vec<_> = r
            .transfers
            .iter()
            .filter_map(|(id, t)| Some((*id, over(t)?)))
            .collect();
        for (id, why) in ended {
            r.end(id, why, None)
        }
        let minute = Duration::from_secs(60);
        r.wrong
            .retain(|_, w| w.back().is_some_and(|t| t.elapsed() < minute));
    }
}
pub fn router(set: Settings) -> Router {
    let s = Arc::new(Shared {
        set,
        rooms: Mutex::default(),
    });
    let weak = Arc::downgrade(&s);
    tokio::spawn(async move {
        let mut tick = interval(Duration::from_millis(500));
        loop {
            tick.tick().await;
            let Some(s) = weak.upgrade() else { break };
            s.sweep()
        }
    });
    Router::new()
        .route("/v1/transfers", get(connect))
        .route("/holen", get(page))
        .route("/gesund", get(|| async { "ok" }))
        .with_state(s)
}
/// For people who open the link in a browser. The code stays behind the `#`, so
/// it never gets here.
async fn page() -> Response {
    let safe = [
        (header::REFERRER_POLICY, "no-referrer"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; form-action 'none'; base-uri 'none'",
        ),
    ];
    (safe, Html(include_str!("holen.html"))).into_response()
}
async fn connect(
    State(s): State<Arc<Shared>>,
    ConnectInfo(from): ConnectInfo<SocketAddr>,
    head: HeaderMap,
    up: WebSocketUpgrade,
) -> Response {
    let told = head.get("x-forwarded-for").and_then(|v| v.to_str().ok());
    let told = told.and_then(|v| v.rsplit(',').next()?.trim().parse().ok());
    let ip = told.filter(|_| s.set.proxy).unwrap_or(from.ip());
    up.max_message_size(FRAME + 1)
        .max_frame_size(FRAME + 1)
        .on_upgrade(move |socket| async move { serve(&s, ip, socket).await })
        .into_response()
}
/// Writes on its own, so that a slow device holds up nobody but its partner.
async fn write(
    mut to: futures_util::stream::SplitSink<WebSocket, Message>,
    mut rest: Receiver<Out>,
) {
    let mut alive = interval(ALIVE);
    loop {
        let (m, last) = tokio::select! {
            m = rest.recv() => match m {
                Some(Out::Frame(b)) => (Message::Binary(b), false),
                Some(Out::Text(t)) => {
                    let last = matches!(t, ToDevice::Closed { .. });
                    let Ok(t) = serde_json::to_string(&t) else { break };
                    (Message::Text(t.into()), last)
                }
                None => break,
            },
            _ = alive.tick() => {
                let t = serde_json::to_string(&ToDevice::Alive {}).unwrap_or_default();
                (Message::Text(t.into()), false)
            }
        };
        if !matches!(
            timeout(Duration::from_secs(20), to.send(m)).await,
            Ok(Ok(()))
        ) || last
        {
            break;
        }
    }
    let _ = timeout(Duration::from_secs(2), to.send(Message::Close(None))).await;
}
async fn serve(s: &Shared, ip: IpAddr, socket: WebSocket) {
    let (to, mut from) = socket.split();
    let (out, rest) = channel(32);
    let mut writer = tokio::spawn(write(to, rest));
    let refuse = |why: &str| {
        let reason = why.into();
        let _ = out.try_send(Out::Text(ToDevice::Closed { reason }));
    };
    let first = timeout(Duration::from_secs(10), from.next()).await;
    let first = match first {
        Ok(Some(Ok(Message::Text(t)))) if t.len() <= TEXT => serde_json::from_str(&t).ok(),
        _ => None,
    };
    let at = match first {
        Some(m) => s.enter(ip, m, out.clone()),
        None => Err(NONSENSE),
    };
    match at {
        Ok(at) => {
            let end = tokio::select! {
                e = read(s, at, &mut from) => e,
                _ = &mut writer => Ok(()),
            };
            s.rooms().lost(at);
            if let Err(why) = end {
                refuse(why)
            }
        }
        Err(why) => refuse(why),
    }
    drop(out);
    // Windows throws the last message away if we hang up while something of the
    // other side is still unread.
    let read = async { while let Some(Ok(_)) = from.next().await {} };
    let _ = timeout(Duration::from_secs(2), read).await;
    if !writer.is_finished() {
        let _ = timeout(Duration::from_secs(2), writer).await;
    }
}
async fn read(
    s: &Shared,
    at: At,
    from: &mut futures_util::stream::SplitStream<WebSocket>,
) -> Result<(), &'static str> {
    let (mut minute, mut count) = (Instant::now(), 0);
    loop {
        match timeout(ALIVE * 5 / 2, from.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                // Waits for a slow partner: that slows this device down as well.
                if let Some(p) = s.partner(at) {
                    let _ = timeout(Duration::from_secs(30), p.send(Out::Frame(b))).await;
                }
            }
            Ok(Some(Ok(Message::Text(t)))) if t.len() <= TEXT => {
                if minute.elapsed() >= Duration::from_secs(60) {
                    (minute, count) = (Instant::now(), 0)
                }
                count += 1;
                let m = serde_json::from_str(&t).map_err(|_| NONSENSE)?;
                if count > TALK || !s.hear(at, m)? {
                    return Ok(());
                }
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => (),
            Ok(Some(Ok(Message::Text(_)))) => return Err(NONSENSE),
            _ => return Ok(()),
        }
    }
}
/// Tells whoever asks the address it is seen under. Answers are smaller than
/// questions, so nobody can use it against others.
pub async fn mirror(socket: UdpSocket) -> Result<()> {
    let mut b = [0; 128];
    loop {
        let Ok((64, from)) = socket.recv_from(&mut b).await else {
            continue;
        };
        if b.starts_with(b"wyrmdrop") {
            let from = SocketAddr::new(from.ip().to_canonical(), from.port());
            let a = [&b[8..24], from.to_string().as_bytes()].concat();
            let _ = socket
                .send_to(&a[..a.len().min(64)], from_wire(&socket, from))
                .await;
        }
    }
}
/// The address as this socket needs it.
fn from_wire(socket: &UdpSocket, a: SocketAddr) -> SocketAddr {
    match (socket.local_addr(), a.ip()) {
        (Ok(l), IpAddr::V4(v4)) if l.is_ipv6() => (v4.to_ipv6_mapped(), a.port()).into(),
        _ => a,
    }
}
