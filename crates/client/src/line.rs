//! The line to the server. Comes back by itself after an interruption.
use anyhow::{Context, Result, bail};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::{interval, sleep, timeout};
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async_with_config};
use wyrmdrop_core::secure::FRAME;
use wyrmdrop_core::wire::{ALIVE, LEASE, ToDevice, ToServer};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
pub enum Up {
    Text(ToServer),
    /// The number of the round comes first.
    Frame(Vec<u8>),
}
pub enum News {
    Told(ToDevice),
    Paired {
        round: u8,
        port: u16,
        frames: Receiver<Vec<u8>>,
    },
    Lost,
    /// For good.
    Over(String),
}
pub struct Line {
    pub up: Sender<Up>,
    pub news: Receiver<News>,
}
/// The text comes from outside and is shown to people.
pub fn short(s: &str, n: usize) -> String {
    s.chars().filter(|c| !c.is_control()).take(n).collect()
}
async fn dial(server: &str, first: &ToServer) -> Result<Socket> {
    let url = match server.strip_prefix("https://") {
        Some(name) => format!("wss://{name}/v1/transfers"),
        // `code::server` lets this through for one's own computer only.
        None => format!("{}/v1/transfers", server.replacen("http://", "ws://", 1)),
    };
    let mut c = WebSocketConfig::default();
    c.max_message_size = Some(FRAME + 1);
    c.max_frame_size = Some(FRAME + 1);
    let go = async {
        let (mut s, _) = connect_async_with_config(url, Some(c), true).await?;
        s.send(Message::text(serde_json::to_string(first)?)).await?;
        anyhow::Ok(s)
    };
    let s = timeout(Duration::from_secs(10), go).await;
    s.ok().and_then(Result::ok).context(AWAY)
}
const AWAY: &str = "Server nicht erreichbar";
impl Line {
    pub async fn start(server: String, first: ToServer) -> Result<Self> {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
        let socket = dial(&server, &first).await?;
        let (up, rest) = channel(32);
        let (tell, news) = channel(32);
        tokio::spawn(async move {
            let why = match keep(&server, socket, rest, &tell).await {
                Ok(why) => why,
                Err(e) => e.to_string(),
            };
            let _ = tell.send(News::Over(why)).await;
        });
        Ok(Self { up, news })
    }
}
async fn keep(
    server: &str,
    mut socket: Socket,
    mut rest: Receiver<Up>,
    tell: &Sender<News>,
) -> Result<String> {
    let mut pass = None;
    loop {
        let (to, from) = socket.split();
        let end = tokio::select! {
            end = read(from, tell, &mut pass) => end?,
            gone = write(to, &mut rest) => if gone { return Ok(String::new()) } else { None },
        };
        if let Some(why) = end {
            return Ok(why);
        }
        let Some(pass) = pass.clone() else {
            bail!("Verbindung zum Server verloren")
        };
        tell.send(News::Lost).await?;
        let since = Instant::now();
        socket = loop {
            if since.elapsed() >= LEASE {
                bail!("Verbindung zum Server verloren")
            }
            let again = ToServer::Resume { pass: pass.clone() };
            tokio::select! {
                s = dial(server, &again) => match s {
                    Ok(s) => break s,
                    _ => sleep(Duration::from_secs(1)).await,
                },
                // Frames of the old round are of no use any more.
                m = drain(&mut rest) => return Ok(m),
            }
        };
    }
}
async fn drain(rest: &mut Receiver<Up>) -> String {
    while rest.recv().await.is_some() {}
    String::new()
}
/// Some(reason) when the server has ended it, None when the line broke.
async fn read(
    mut from: SplitStream<Socket>,
    tell: &Sender<News>,
    pass: &mut Option<String>,
) -> Result<Option<String>> {
    let mut frames: Option<(u8, Sender<Vec<u8>>)> = None;
    loop {
        match timeout(ALIVE * 5 / 2, from.next()).await {
            Ok(Some(Ok(Message::Binary(b)))) => {
                if let (Some((round, to)), Some((n, b))) = (&frames, b.split_first())
                    && n == round
                {
                    // Nobody listens any more: the round is over.
                    let _ = to.send(b.to_vec()).await;
                }
            }
            Ok(Some(Ok(Message::Text(t)))) => {
                let m = serde_json::from_str(&t).context("Unerwartete Antwort des Servers")?;
                match m {
                    ToDevice::Alive {} => (),
                    ToDevice::Closed { reason } => return Ok(Some(short(&reason, 120))),
                    ToDevice::Paired { round, port } => {
                        let (to, rest) = channel(64);
                        frames = Some((round, to));
                        let frames = rest;
                        tell.send(News::Paired {
                            round,
                            port,
                            frames,
                        })
                        .await?
                    }
                    m => {
                        if let ToDevice::Opened { pass: p, .. } | ToDevice::Claimed { pass: p } = &m
                        {
                            *pass = Some(p.clone())
                        }
                        tell.send(News::Told(m)).await?
                    }
                }
            }
            Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) => (),
            _ => return Ok(None),
        }
    }
}
/// True when nobody needs the line any more.
async fn write(mut to: SplitSink<Socket, Message>, rest: &mut Receiver<Up>) -> bool {
    let mut alive = interval(ALIVE);
    alive.reset();
    loop {
        let (m, last) = tokio::select! {
            m = rest.recv() => match m {
                Some(Up::Frame(b)) => (Message::binary(b), false),
                Some(Up::Text(m)) => (text(&m), matches!(m, ToServer::Leave {})),
                None => (text(&ToServer::Leave {}), true),
            },
            _ = alive.tick() => (text(&ToServer::Alive {}), false),
        };
        let ok = matches!(
            timeout(Duration::from_secs(20), to.send(m)).await,
            Ok(Ok(()))
        );
        if last || !ok {
            return last;
        }
    }
}
fn text(m: &ToServer) -> Message {
    Message::text(serde_json::to_string(m).unwrap_or_default())
}
