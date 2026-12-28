//! Reads the files that go out and stores those that come in. Disks are slow and
//! block, so both have a thread of their own.
use crate::pipe::{PIECE, piece};
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc::{Receiver, Sender};
use wyrmdrop_core::files::{Entry, Selection, unchanged};
use wyrmdrop_core::store::{BLOCK, Store};
use wyrmdrop_core::wire::{Inner, Wanted};

/// That much may be on its way. It also limits the memory.
const WINDOW: u64 = 16 << 20;

#[derive(Default)]
struct State {
    jobs: VecDeque<Wanted>,
    sent: u64,
    written: u64,
    paused: bool,
    stop: bool,
    /// Bytes in a second. 0 is as fast as it goes.
    limit: u64,
    /// When the next piece may go.
    due: Option<Instant>,
}
impl State {
    /// How long this piece has to wait.
    fn turn(&mut self, bytes: usize) -> Duration {
        if self.limit == 0 {
            self.due = None;
            return Duration::ZERO;
        }
        let now = Instant::now();
        let from = self.due.map_or(now, |d| d.max(now));
        let took = Duration::from_secs_f64(bytes as f64 / self.limit as f64);
        self.due = Some(from + took);
        from - now
    }
}
#[derive(Default)]
pub struct Flow {
    state: Mutex<State>,
    news: Condvar,
}
impl Flow {
    fn with(&self, f: impl FnOnce(&mut State)) {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()));
        self.news.notify_all()
    }
    pub fn add(&self, jobs: Vec<Wanted>) {
        self.with(|s| s.jobs.extend(jobs))
    }
    pub fn written(&self, n: u64) {
        self.with(|s| s.written = n.clamp(s.written, s.sent))
    }
    pub fn pause(&self, on: bool) {
        self.with(|s| s.paused = on)
    }
    pub fn limit(&self, bytes: u64) {
        self.with(|s| s.limit = bytes)
    }
    fn wait(&self, ready: impl Fn(&State) -> bool) -> Option<std::sync::MutexGuard<'_, State>> {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let s = self.news.wait_while(s, |s| !s.stop && !ready(s));
        let s = s.unwrap_or_else(|e| e.into_inner());
        (!s.stop).then_some(s)
    }
}
/// Stops the thread when the round is over.
pub struct Stop(pub Arc<Flow>);
impl Drop for Stop {
    fn drop(&mut self) {
        self.0.with(|s| s.stop = true)
    }
}
enum Read1 {
    Sent(String),
    Changed,
    /// Nobody listens any more.
    Over,
}
pub fn pump(sel: &Selection, flow: &Flow, to: &Sender<Vec<u8>>) {
    loop {
        let Some(mut s) = flow.wait(|s| !s.jobs.is_empty()) else {
            return;
        };
        let Some(job) = s.jobs.pop_front() else {
            continue;
        };
        drop(s);
        let i = job.file as usize;
        let (Some(e), Some(p)) = (sel.manifest.entries.get(i), sel.sources.get(i)) else {
            return;
        };
        let file = job.file;
        let m = match one(p, e, &job, flow, to) {
            Read1::Sent(sha256) => Inner::End { file, sha256 },
            Read1::Changed => Inner::Changed { file },
            Read1::Over => return,
        };
        let text = serde_json::to_vec(&m).unwrap_or_default();
        let frame = [&[wyrmdrop_core::wire::LAST], &text[..]].concat();
        if to.blocking_send(frame).is_err() {
            return;
        }
    }
}
fn one(p: &Path, e: &Entry, job: &Wanted, flow: &Flow, to: &Sender<Vec<u8>>) -> Read1 {
    use sha2::{Digest, Sha256};
    let same = || std::fs::symlink_metadata(p).is_ok_and(|m| unchanged(&m, e));
    let Some(mut f) = std::fs::File::open(p).ok().filter(|_| same()) else {
        return Read1::Changed;
    };
    let size = e.size.unwrap_or(0);
    let mut sum = Sha256::new();
    let mut b = vec![0; BLOCK.min(size) as usize];
    let mut at = 0;
    while at < size {
        let n = (size - at).min(BLOCK) as usize;
        if f.read_exact(&mut b[..n]).is_err() {
            return Read1::Changed;
        }
        sum.update(&b[..n]);
        let block = (at / BLOCK) as u32;
        if !job.have.iter().any(|h| (h.0..h.1).contains(&block)) {
            for (i, c) in b[..n].chunks(PIECE).enumerate() {
                let ready = |s: &State| !s.paused && s.sent - s.written < WINDOW;
                let Some(mut s) = flow.wait(ready) else {
                    return Read1::Over;
                };
                s.sent += c.len() as u64;
                let turn = s.turn(c.len());
                drop(s);
                std::thread::sleep(turn);
                let frame = piece(job.file, at + (i * PIECE) as u64, c);
                if to.blocking_send(frame).is_err() {
                    return Read1::Over;
                }
            }
        }
        at += n as u64;
    }
    if !same() {
        return Read1::Changed;
    }
    Read1::Sent(hex::encode(sum.finalize()))
}
pub enum Order {
    Write(u32, u64, Vec<u8>),
    End(u32, String),
    Changed(u32),
}
pub enum Done {
    Written(u64),
    Saved(u32, bool),
    /// It changed at the sender, so it stays out.
    Left(u32),
    /// Such as a full disk.
    Failed(String),
}
pub fn keep(store: &Mutex<Store>, mut orders: Receiver<Order>, tell: &Sender<Done>) {
    let mut store = store.lock().unwrap_or_else(|e| e.into_inner());
    let (mut bytes, mut told) = (0, 0);
    while let Some(o) = orders.blocking_recv() {
        let done = match o {
            Order::Write(file, offset, b) => store.write(file, offset, &b).map(|()| {
                bytes += b.len() as u64;
                // The last ones of a file are told with its end.
                (bytes - told >= BLOCK).then(|| {
                    told = bytes;
                    Done::Written(bytes)
                })
            }),
            Order::End(file, sum) => {
                if told != bytes {
                    told = bytes;
                    if tell.blocking_send(Done::Written(bytes)).is_err() {
                        return;
                    }
                }
                store
                    .finish(file, &sum)
                    .map(|ok| Some(Done::Saved(file, ok)))
            }
            Order::Changed(file) => {
                store.give_up(file);
                Ok(Some(Done::Left(file)))
            }
        };
        let (m, last) = match done {
            Ok(None) => continue,
            Ok(Some(m)) => (m, false),
            Err(e) => (Done::Failed(e.to_string()), true),
        };
        if tell.blocking_send(m).is_err() || last {
            return;
        }
    }
}
