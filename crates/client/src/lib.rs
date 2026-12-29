//! One transfer from the code to the last file. The window only shows the `View`
//! and says what the person does.
mod direct;
mod flow;
mod line;
mod pipe;
use anyhow::{Context, Result, bail, ensure};
use direct::{Door, TRY};
use flow::{Done, Flow, Order, Stop, keep, pump};
use line::{Line, News, Up, short};
use pipe::{Event, Pipe, Safe};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio::time::{sleep, timeout};
use wyrmdrop_core::code::Code;
use wyrmdrop_core::files::{Manifest, Selection};
use wyrmdrop_core::secure::{Meeting, Role, Root, answer};
use wyrmdrop_core::store::{Existing, Store};
use wyrmdrop_core::wire::{Inner, ToDevice, ToServer};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Phase {
    /// Nobody is there yet.
    Waiting,
    /// Proving that both have the same code.
    Meeting,
    /// The sender looks at who came, the receiver at what there is.
    Asking,
    Moving,
    /// All is well.
    Done,
    /// Ended before that.
    Ended,
}
#[derive(Clone)]
pub struct View {
    pub phase: Phase,
    /// What to tell the other person, and until when.
    pub code: Option<(Code, Instant)>,
    /// Name of the other device, once it has proven the code.
    pub partner: String,
    pub manifest: Arc<Manifest>,
    /// None while there is no connection.
    pub direct: Option<bool>,
    /// Scope of this session. Unrequested files are not credited as transferred.
    pub total: u64,
    pub files: usize,
    pub reused: u64,
    pub current: Option<u32>,
    pub done: u64,
    pub saved: usize,
    /// Source changed during the transfer.
    pub left_out: usize,
    pub paused: (bool, bool),
    /// Receiver only: what to show in the folder.
    pub place: Option<PathBuf>,
    pub end: String,
}
impl View {
    fn moving(
        &mut self,
        excluded: (usize, u64),
        present: u64,
        pending: usize,
        current: Option<u32>,
    ) {
        // Keep the original selection across automatic reconnects.
        if self.phase != Phase::Moving {
            self.total = self.manifest.total().saturating_sub(excluded.1);
            self.files = self.manifest.files().saturating_sub(excluded.0);
            self.reused = present.saturating_sub(excluded.1).min(self.total);
        }
        let missing = self.manifest.total().saturating_sub(present);
        self.done = self.total.saturating_sub(missing);
        self.saved = self.files.saturating_sub(pending + self.left_out);
        self.current = current;
        self.phase = Phase::Moving;
    }
    pub fn omitted(&self) -> usize {
        self.manifest.files().saturating_sub(self.files)
    }
}
pub enum Do {
    /// The sender knows this device.
    Approve,
    Accept {
        folder: PathBuf,
        existing: Existing,
        skip: Vec<u32>,
    },
    Pause(bool),
    /// The sender goes no faster than this many bytes a second. 0 ends that.
    Limit(u64),
    End,
}
pub struct Session {
    pub view: watch::Receiver<View>,
    pub act: mpsc::Sender<Do>,
}
#[derive(Clone)]
pub struct Meet {
    pub server: String,
    /// What the other person reads.
    pub name: String,
    pub relay_only: bool,
}
pub fn send(m: Meet, access: String, files: Selection) -> Session {
    start(
        m,
        Side::Sender(Arc::new(files)),
        ToServer::Open { access },
        None,
    )
}
pub fn receive(m: Meet, code: Code) -> Session {
    let first = ToServer::Claim { place: code.place };
    start(m, Side::Receiver(None), first, Some(code))
}
type Taken = (String, Arc<Mutex<Store>>, PathBuf);
enum Side {
    Sender(Arc<Selection>),
    /// What was accepted, so that nobody is asked twice.
    Receiver(Option<Taken>),
}
struct Ctx {
    meet: Meet,
    side: Side,
    code: Option<Code>,
    root: Option<Root>,
    tried: bool,
    approved: bool,
    paused: bool,
    limit: u64,
    show: watch::Sender<View>,
    acts: mpsc::Receiver<Do>,
    up: mpsc::Sender<Up>,
}
fn start(meet: Meet, side: Side, first: ToServer, code: Option<Code>) -> Session {
    let manifest = match &side {
        Side::Sender(s) => Arc::new(s.manifest.clone()),
        _ => Arc::default(),
    };
    let phase = match side {
        Side::Sender(_) => Phase::Waiting,
        _ => Phase::Meeting,
    };
    let (show, view) = watch::channel(View {
        phase,
        code: None,
        partner: String::new(),
        manifest,
        direct: None,
        total: 0,
        files: 0,
        reused: 0,
        current: None,
        done: 0,
        saved: 0,
        left_out: 0,
        paused: (false, false),
        place: None,
        end: String::new(),
    });
    let (act, acts) = mpsc::channel(16);
    tokio::spawn(async move {
        let out = show.clone();
        let end = async {
            let line = Line::start(meet.server.clone(), first).await?;
            let ctx = Ctx {
                meet,
                side,
                code,
                root: None,
                tried: false,
                approved: false,
                paused: false,
                limit: 0,
                show,
                acts,
                up: line.up.clone(),
            };
            run(ctx, line.news).await
        };
        let end = end.await;
        out.send_modify(|v| {
            (v.code, v.direct) = (None, None);
            (v.phase, v.end) = match end {
                Ok(()) => (Phase::Done, String::new()),
                Err(e) => (Phase::Ended, e.to_string()),
            }
        });
    });
    Session { view, act }
}
const LEFT: &str = "Beendet";
const GUESSED: &str = "Jemand hat einen falschen Code benutzt. Erzeuge einen neuen.";
async fn run(mut c: Ctx, mut news: mpsc::Receiver<News>) -> Result<()> {
    let mut next = None;
    loop {
        let Some((round, port, frames)) = next.take() else {
            tokio::select! {
                n = news.recv() => match n.context(LEFT)? {
                    News::Told(m) => c.told(m)?,
                    News::Paired { round, port, frames } => next = Some((round, port, frames)),
                    News::Lost => c.show.send_modify(|v| v.direct = None),
                    News::Over(why) => bail!(why),
                },
                a = c.acts.recv() => match a {
                    Some(Do::Pause(on)) => c.pause(on),
                    Some(Do::Limit(bytes)) => c.limit = bytes,
                    Some(Do::End) | None => return c.leave().await,
                    _ => (),
                },
            }
            continue;
        };
        let up = c.up.clone();
        let mut over = None;
        let end = {
            let work = c.round(round, port, frames);
            tokio::pin!(work);
            loop {
                tokio::select! {
                    biased;
                    r = &mut work => break Some(r),
                    n = news.recv(), if over.is_none() => match n.context(LEFT)? {
                        News::Paired { round, port, frames } => {
                            next = Some((round, port, frames));
                            break None
                        }
                        // The last words may still be on their way.
                        News::Over(why) => over = Some((why, Instant::now())),
                        // Without the server the round ends by itself, unless it
                        // does not need it.
                        _ => (),
                    },
                    _ = sleep(Duration::from_millis(1500)), if over.is_some() => break None,
                }
            }
        };
        c.show.send_modify(|v| v.direct = None);
        match end {
            Some(Ok(true)) => {
                let _ = up.send(Up::Text(ToServer::Leave {})).await;
                return Ok(());
            }
            Some(Err(e)) => {
                let _ = up.send(Up::Text(ToServer::Leave {})).await;
                return Err(e);
            }
            // Broken off. The server brings both together once more.
            Some(Ok(false)) if over.is_none() => {
                if c.root.is_none() {
                    let _ = up.send(Up::Text(ToServer::Leave {})).await;
                    match c.role() {
                        Role::Sender => bail!(GUESSED),
                        Role::Receiver => {
                            bail!("Der Code stimmt nicht. Lass dir einen neuen geben.")
                        }
                    }
                }
                let _ = up.send(Up::Text(ToServer::Again { round })).await;
            }
            _ => (),
        }
        if let Some((why, _)) = over {
            // The receiver leaves when the digits differ.
            ensure!(c.root.is_some(), GUESSED);
            bail!(why)
        }
    }
}
/// Handles the end of a connection: Ok(false) means to go on over a new one.
fn broken<T>(r: Result<T>) -> Result<Option<T>> {
    match r {
        Err(e) if e.to_string() == pipe::BROKEN => Ok(None),
        r => r.map(Some),
    }
}
macro_rules! line {
    ($e:expr) => {
        match broken($e)? {
            Some(v) => v,
            None => return Ok(false),
        }
    };
}
impl Ctx {
    fn told(&mut self, m: ToDevice) -> Result<()> {
        if let ToDevice::Opened { place, seconds, .. } = m {
            let code = Code::new(place)?;
            self.code = Some(code.clone());
            let until = Instant::now() + Duration::from_secs(seconds.min(3600));
            self.show.send_modify(|v| v.code = Some((code, until)))
        }
        Ok(())
    }
    fn pause(&mut self, on: bool) {
        self.paused = on;
        self.show.send_modify(|v| v.paused.0 = on)
    }
    async fn leave(&mut self) -> Result<()> {
        let _ = self.up.send(Up::Text(ToServer::Leave {})).await;
        bail!(LEFT)
    }
    fn role(&self) -> Role {
        match self.side {
            Side::Sender(_) => Role::Sender,
            _ => Role::Receiver,
        }
    }
    /// One connection from start to end. True when everything is there.
    async fn round(
        &mut self,
        round: u8,
        port: u16,
        frames: mpsc::Receiver<Vec<u8>>,
    ) -> Result<bool> {
        let me = self.role();
        let mut relay = Pipe::relay(self.up.clone(), round, frames);
        let root = match &self.root {
            Some(r) => r.clone(),
            None => {
                // Every try is a guess for somebody in between. There is only one.
                ensure!(
                    !std::mem::replace(&mut self.tried, true),
                    "Der Code ist verbraucht. Erzeuge einen neuen."
                );
                self.show
                    .send_modify(|v| (v.phase, v.code) = (Phase::Meeting, None));
                let code = self.code.take().context(LEFT)?;
                if me == Role::Sender {
                    let (meeting, hello) = Meeting::start(&code)?;
                    line!(relay.say(hello).await);
                    meeting.finish(&line!(relay.hear().await))?
                } else {
                    let (root, reply) = answer(&code, &line!(relay.hear().await))?;
                    line!(relay.say(reply).await);
                    root
                }
            }
        };
        let over = Safe::start(relay, &root, me, &format!("relay {round}")).await;
        let mut over = line!(over);
        self.root = Some(root.clone());
        let (mut safe, direct) = match line!(self.way(&mut over, &root, round, port).await) {
            Some(s) => (s, true),
            None => (over, false),
        };
        self.show.send_modify(|v| v.direct = Some(direct));
        let name = short(&self.meet.name, 40);
        line!(safe.say(&Inner::Hello { name }).await);
        if self.paused {
            line!(safe.say(&Inner::Pause { on: true }).await);
        }
        self.show.send_modify(|v| v.paused.1 = false);
        let end = match me {
            Role::Sender => self.give(&mut safe).await,
            Role::Receiver => self.take(&mut safe).await,
        };
        if !matches!(end, Ok(false)) {
            if let Err(e) = &end {
                // Said at once, the farewell may take a while.
                self.show
                    .send_modify(|v| (v.phase, v.end) = (Phase::Ended, e.to_string()));
                let _ = timeout(Duration::from_secs(1), safe.say(&Inner::Cancel {})).await;
            }
            // Everything that was said still goes out.
            let Safe { to, done, .. } = safe;
            drop(to);
            let _ = timeout(Duration::from_secs(4), done).await;
        }
        end
    }
    /// Looks for a way without the server. Both know the outcome afterwards.
    async fn way(
        &self,
        over: &mut Safe,
        root: &Root,
        round: u8,
        port: u16,
    ) -> Result<Option<Safe>> {
        let door = match self.meet.relay_only {
            true => None,
            false => Door::open(&self.meet.server, port).await.ok(),
        };
        let addresses = door
            .as_ref()
            .map(|d| d.addresses.clone())
            .unwrap_or_default();
        over.say(&Inner::Paths { addresses }).await?;
        let theirs = loop {
            if let Event::Message(Inner::Paths { addresses }) = over.hear().await? {
                break addresses;
            }
        };
        let door = door.filter(|d| !d.addresses.is_empty() && !theirs.is_empty());
        let name = format!("direct {round}");
        if self.role() == Role::Sender {
            let found = match door {
                Some(d) => timeout(TRY, d.go(&theirs, Role::Sender, root, &name)).await,
                None => Ok(Err(anyhow::anyhow!(""))),
            };
            let found = found.ok().and_then(Result::ok);
            match &found {
                Some(s) => s.say(&Inner::Way { direct: true }).await?,
                None => over.say(&Inner::Way { direct: false }).await?,
            }
            return Ok(found);
        }
        let search = async {
            match door {
                Some(d) => match d.go(&theirs, Role::Receiver, root, &name).await {
                    Ok(s) => s,
                    Err(_) => std::future::pending().await,
                },
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            s = search => Ok(Some(s)),
            m = over.hear() => match m? {
                Event::Message(Inner::Way { direct: false }) => Ok(None),
                _ => bail!("Unerwartete Nachricht"),
            },
            _ = sleep(TRY * 3) => bail!(pipe::BROKEN),
        }
    }
    async fn give(&mut self, safe: &mut Safe) -> Result<bool> {
        let Side::Sender(sel) = &self.side else {
            bail!(LEFT)
        };
        let sel = sel.clone();
        let flow = Arc::new(Flow::default());
        let _stop = Stop(flow.clone());
        flow.pause(self.paused);
        flow.limit(self.limit);
        let (mut started, mut known) = (false, false);
        let (mut base, mut open) = (0, HashMap::<u32, u8>::new());
        let mut order = std::collections::VecDeque::new();
        loop {
            tokio::select! {
                biased;
                a = self.acts.recv() => match a {
                    Some(Do::Approve) if known && !self.approved => {
                        self.approved = true;
                        let manifest = sel.manifest.clone();
                        line!(safe.say(&Inner::Offer { manifest }).await);
                    }
                    Some(Do::Pause(on)) => {
                        self.pause(on);
                        flow.pause(on || self.show.borrow().paused.1);
                        line!(safe.say(&Inner::Pause { on }).await);
                    }
                    Some(Do::Limit(bytes)) => {
                        self.limit = bytes;
                        flow.limit(bytes);
                    }
                    Some(Do::End) | None => bail!(LEFT),
                    _ => (),
                },
                e = safe.hear() => match line!(e) {
                    Event::Message(Inner::Hello { name }) if !known => {
                        known = true;
                        self.show.send_modify(|v| {
                            v.partner = short(&name, 40);
                            if !self.approved { v.phase = Phase::Asking }
                        });
                        if self.approved {
                            let manifest = sel.manifest.clone();
                            line!(safe.say(&Inner::Offer { manifest }).await);
                        }
                    }
                    Event::Message(Inner::Accept { wanted }) if self.approved && !started => {
                        started = true;
                        let size = |w: &wyrmdrop_core::wire::Wanted| {
                            sel.manifest.entries.get(w.file as usize).and_then(|e| e.size)
                        };
                        ensure!(wanted.iter().all(|w| size(w).is_some()), "Unerwartete Nachricht");
                        ensure!(wanted.len() <= sel.sources.len(), "Unerwartete Nachricht");
                        let present=there(&sel.manifest,&wanted)?;
                        open = wanted.iter().map(|w| (w.file, 0)).collect();
                        ensure!(open.len()==wanted.len(),"Unerwartete Nachricht");
                        order.extend(wanted.iter().map(|w|w.file));
                        // The wire does not distinguish skipped from already complete.
                        let excluded=(sel.manifest.files()-open.len(),sel.manifest.total()-wanted.iter().filter_map(size).sum::<u64>());
                        self.show.send_modify(|v|{
                            v.moving(excluded,present,open.len(),order.front().copied());
                            base=v.done;
                        });
                        flow.add(wanted);
                        let (sel, flow, to) = (sel.clone(), flow.clone(), safe.to.clone());
                        std::thread::spawn(move || pump(&sel, &flow, &to));
                    }
                    Event::Message(Inner::Written { bytes }) if started => {
                        flow.written(bytes);
                        self.show.send_modify(|v| v.done = base.saturating_add(bytes).min(v.total));
                    }
                    Event::Message(Inner::Saved { file, fine }) if open.contains_key(&file) => {
                        let tries = open.remove(&file).unwrap_or(0);
                        ensure!(order.pop_front()==Some(file),"Unerwartete Nachricht");
                        if fine {
                            self.show.send_modify(|v| {v.saved += 1;v.current=order.front().copied();})
                        } else {
                            order.push_back(file);
                            // The receiver has thrown it away and gets it once more.
                            ensure!(tries < 2, "Eine Datei kommt beschädigt an");
                            open.insert(file, tries + 1);
                            flow.add(vec![wyrmdrop_core::wire::Wanted { file, have: vec![] }]);
                        }
                    }
                    Event::Message(Inner::Changed { file }) if open.remove(&file).is_some() => {
                        ensure!(order.pop_front()==Some(file),"Unerwartete Nachricht");
                        self.show.send_modify(|v| {v.left_out += 1;v.current=order.front().copied();})
                    }
                    Event::Message(Inner::Pause { on }) => {
                        self.show.send_modify(|v| v.paused.1 = on);
                        flow.pause(on || self.paused);
                    }
                    Event::Message(Inner::Finished {}) if started => {
                        ensure!(open.is_empty(),"Unerwartete Nachricht");
                        line!(safe.say(&Inner::Finished {}).await);
                        return Ok(true);
                    }
                    Event::Message(Inner::Cancel {}) => bail!("Die Gegenstelle hat abgebrochen"),
                    _ => bail!("Unerwartete Nachricht"),
                },
            }
        }
    }
    async fn take(&mut self, safe: &mut Safe) -> Result<bool> {
        let mut offered: Option<Manifest> = None;
        let mut disk: Option<(mpsc::Sender<Order>, mpsc::Receiver<Done>)> = None;
        let (mut base, mut left) = (0, 0usize);
        let mut order = std::collections::VecDeque::new();
        loop {
            // Begins to write as soon as it is clear what and where.
            if let (Some(m), Side::Receiver(Some((id, store, _))), None) =
                (&offered, &self.side, &disk)
            {
                ensure!(m.id() == *id, "Die Auswahl hat sich geändert");

                let store = store.clone();
                let work = {
                    let store = store.clone();
                    move || {
                        let mut s = store.lock().unwrap_or_else(|e| e.into_inner());
                        let w = s.wanted()?;
                        anyhow::Ok((s.there(&w), s.skipped(), s.complete(), w))
                    }
                };
                let (there, skipped, complete, wanted) =
                    tokio::task::spawn_blocking(work).await??;
                left = wanted.len();
                order.extend(wanted.iter().map(|w| w.file));
                self.show.send_modify(|v| {
                    v.moving(skipped, there, left, order.front().copied());
                    base = v.done;
                });
                line!(safe.say(&Inner::Accept { wanted }).await);
                if complete {
                    return self.finish(safe).await;
                }
                let (to, orders) = mpsc::channel(64);
                let (tell, done) = mpsc::channel(64);
                std::thread::spawn(move || keep(&store, orders, &tell));
                disk = Some((to, done));
            }
            let written = async {
                match &mut disk {
                    Some((_, d)) => d.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                a = self.acts.recv() => match a {
                    Some(Do::Accept { folder, existing, skip }) if disk.is_none() => {
                        let Some(m) = offered.clone() else { continue };
                        let (id, at) = (m.id(), folder.clone());
                        let open = move || Store::open(&at, m, existing, &skip);
                        let store = tokio::task::spawn_blocking(open).await??;
                        let place = store.shown();
                        self.side = Side::Receiver(Some((id, Arc::new(Mutex::new(store)), place)));
                    }
                    Some(Do::Pause(on)) => {
                        self.pause(on);
                        line!(safe.say(&Inner::Pause { on }).await);
                    }
                    Some(Do::End) | None => bail!(LEFT),
                    _ => (),
                },
                d = written => match d.context("Schreiben nicht möglich")? {
                    Done::Written(bytes) => {
                        self.show.send_modify(|v| v.done = base.saturating_add(bytes).min(v.total));
                        line!(safe.say(&Inner::Written { bytes }).await);
                    }
                    Done::Saved(file, fine) => {
                        ensure!(order.pop_front()==Some(file),"Unerwartete Nachricht");
                        if !fine {order.push_back(file);}
                        self.show.send_modify(|v| {v.saved += usize::from(fine);v.current=order.front().copied();});
                        line!(safe.say(&Inner::Saved { file, fine }).await);
                        left -= fine as usize;
                        if left == 0 {
                            drop(disk);
                            return self.finish(safe).await;
                        }
                    }
                    Done::Left(file) => {
                        ensure!(order.pop_front()==Some(file),"Unerwartete Nachricht");
                        self.show.send_modify(|v| {v.left_out += 1;v.current=order.front().copied();});
                        line!(safe.say(&Inner::Changed { file }).await);
                        left -= 1;
                        if left == 0 {
                            drop(disk);
                            return self.finish(safe).await;
                        }
                    }
                    Done::Failed(why) => bail!(why),
                },
                e = safe.hear() => {
                    let order = match line!(e) {
                        Event::Data { file, offset, bytes } => Order::Write(file, offset, bytes),
                        Event::Message(Inner::End { file, sha256 }) => Order::End(file, sha256),
                        Event::Message(Inner::Changed { file }) => Order::Changed(file),
                        Event::Message(Inner::Hello { name }) => {
                            self.show.send_modify(|v| v.partner = short(&name, 40));
                            continue
                        }
                        Event::Message(Inner::Offer { manifest }) if offered.is_none() => {
                            manifest.check()?;
                            if matches!(self.side, Side::Receiver(None)) {
                                let m = Arc::new(manifest.clone());
                                self.show.send_modify(|v| (v.phase, v.manifest) = (Phase::Asking, m));
                            }
                            offered = Some(manifest);
                            continue
                        }
                        Event::Message(Inner::Pause { on }) => {
                            self.show.send_modify(|v| v.paused.1 = on);
                            continue
                        }
                        Event::Message(Inner::Cancel {}) => bail!("Die Gegenstelle hat abgebrochen"),
                        _ => bail!("Unerwartete Nachricht"),
                    };
                    // Not before it was accepted.
                    let (to, _) = disk.as_ref().context("Unerwartete Nachricht")?;
                    if to.send(order).await.is_err() {
                        // The reason comes from the disk in the next turn.
                        sleep(Duration::from_millis(10)).await
                    }
                }
            }
        }
    }
    async fn finish(&mut self, safe: &mut Safe) -> Result<bool> {
        let _ = safe.say(&Inner::Finished {}).await;
        // From here on nothing can go wrong for this side any more.
        let Side::Receiver(Some((_, _, place))) = &self.side else {
            bail!(LEFT)
        };
        let place = place.clone();
        self.show.send_modify(|v| v.place = Some(place));
        let heard = async {
            while let Ok(e) = safe.hear().await {
                if matches!(e, Event::Message(Inner::Finished {})) {
                    break;
                }
            }
        };
        let _ = timeout(Duration::from_secs(5), heard).await;
        if let Side::Receiver(s) = &mut self.side
            && let Some((_, mut s, _)) = s.take()
        {
            // The disk thread needs a moment to see that it is over.
            for _ in 0..100 {
                match Arc::try_unwrap(s) {
                    Ok(s) => {
                        s.into_inner().unwrap_or_else(|e| e.into_inner()).tidy();
                        break;
                    }
                    Err(back) => s = back,
                }
                sleep(Duration::from_millis(10)).await
            }
        }
        Ok(true)
    }
}
fn there(m: &Manifest, wanted: &[wyrmdrop_core::wire::Wanted]) -> Result<u64> {
    use wyrmdrop_core::store::{BLOCK, blocks};
    let mut missing = 0u64;
    for w in wanted {
        let size = m.entries[w.file as usize]
            .size
            .context("Unerwartete Nachricht")?;
        let mut end = 0;
        let mut available = 0;
        for &(a, b) in &w.have {
            ensure!(
                a >= end && a < b && b <= blocks(size),
                "Unerwartete Nachricht"
            );
            available += (b as u64 * BLOCK).min(size) - a as u64 * BLOCK;
            end = b;
        }
        missing = missing
            .checked_add(size - available)
            .context("Unerwartete Nachricht")?;
    }
    Ok(m.total().saturating_sub(missing))
}
