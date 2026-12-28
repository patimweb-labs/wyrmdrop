//! From frames on some way to messages nobody else can read.
use crate::line::Up;
use anyhow::{Context, Result, ensure};
use std::time::Duration;
use tokio::sync::mpsc::{Receiver, Sender, channel};
use tokio::time::timeout;
use wyrmdrop_core::secure::{Greeting, PLAIN, Role, Root};
use wyrmdrop_core::wire::{DATA, Inner, LARGEST, LAST, PART};

/// Frames go in and out as they are. Whatever keeps the way open is `_hold`.
pub struct Pipe {
    pub to: Sender<Vec<u8>>,
    pub from: Receiver<Vec<u8>>,
    /// Ends when everything was handed over.
    pub done: tokio::task::JoinHandle<()>,
}
impl Pipe {
    /// The way over the server.
    pub fn relay(up: Sender<Up>, round: u8, from: Receiver<Vec<u8>>) -> Self {
        let (to, mut rest) = channel::<Vec<u8>>(8);
        let done = tokio::spawn(async move {
            while let Some(mut b) = rest.recv().await {
                b.insert(0, round);
                if up.send(Up::Frame(b)).await.is_err() {
                    break;
                }
            }
        });
        Self { to, from, done }
    }
    pub async fn say(&self, b: Vec<u8>) -> Result<()> {
        self.to.send(b).await.ok().context(BROKEN)
    }
    pub async fn hear(&mut self) -> Result<Vec<u8>> {
        let m = timeout(Duration::from_secs(20), self.from.recv()).await;
        m.ok().flatten().context(BROKEN)
    }
}
pub const BROKEN: &str = "Verbindung unterbrochen";
pub enum Event {
    Message(Inner),
    Data {
        file: u32,
        offset: u64,
        bytes: Vec<u8>,
    },
}
/// One frame with a piece of a file.
pub const PIECE: usize = PLAIN - 13;
pub fn piece(file: u32, offset: u64, bytes: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(bytes.len() + 13);
    b.push(DATA);
    b.extend(file.to_le_bytes());
    b.extend(offset.to_le_bytes());
    b.extend(bytes);
    b
}
pub struct Safe {
    /// Plain frames.
    pub to: Sender<Vec<u8>>,
    pub from: Receiver<Event>,
    pub done: tokio::task::JoinHandle<()>,
}
impl Safe {
    pub async fn start(mut p: Pipe, root: &Root, me: Role, way: &str) -> Result<Self> {
        let mut g = Greeting::new(root, me, way.as_bytes())?;
        if me == Role::Sender {
            p.say(g.write()?).await?;
            g.read(&p.hear().await?)?;
        } else {
            g.read(&p.hear().await?)?;
            p.say(g.write()?).await?;
        }
        let (mut seal, mut unseal) = g.done()?;
        let (to, mut rest) = channel::<Vec<u8>>(8);
        let (tell, from) = channel(64);
        let Pipe {
            to: raw,
            from: mut frames,
            done,
        } = p;
        let done = tokio::spawn(async move {
            while let Some(b) = rest.recv().await {
                let Ok(b) = seal.seal(&b) else { break };
                if raw.send(b).await.is_err() {
                    break;
                }
            }
            drop(raw);
            let _ = done.await;
        });
        tokio::spawn(async move {
            let mut long = vec![];
            while let Some(b) = frames.recv().await {
                // Whatever does not fit ends the connection, not more.
                let Some(e) = unseal.open(&b).ok().and_then(|b| parse(b, &mut long).ok()) else {
                    break;
                };
                if let Some(e) = e
                    && tell.send(e).await.is_err()
                {
                    break;
                }
            }
        });
        Ok(Self { to, from, done })
    }
    pub async fn say(&self, m: &Inner) -> Result<()> {
        say(&self.to, m).await
    }
    pub async fn hear(&mut self) -> Result<Event> {
        self.from.recv().await.context(BROKEN)
    }
}
pub async fn say(to: &Sender<Vec<u8>>, m: &Inner) -> Result<()> {
    let text = serde_json::to_vec(m)?;
    let mut parts = text.chunks(PLAIN - 1).peekable();
    while let Some(p) = parts.next() {
        let kind = if parts.peek().is_some() { PART } else { LAST };
        to.send([&[kind], p].concat()).await.ok().context(BROKEN)?;
    }
    Ok(())
}
fn parse(b: Vec<u8>, long: &mut Vec<u8>) -> Result<Option<Event>> {
    let (kind, rest) = b.split_first().context("leer")?;
    match *kind {
        PART | LAST => {
            ensure!(long.len() + rest.len() <= LARGEST);
            long.extend(rest);
            if *kind == PART {
                return Ok(None);
            }
            Ok(Some(Event::Message(serde_json::from_slice(
                &std::mem::take(long),
            )?)))
        }
        DATA if rest.len() > 12 => Ok(Some(Event::Data {
            file: u32::from_le_bytes(rest[..4].try_into()?),
            offset: u64::from_le_bytes(rest[4..12].try_into()?),
            bytes: rest[12..].to_vec(),
        })),
        _ => anyhow::bail!("unbekannt"),
    }
}
