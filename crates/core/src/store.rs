//! Writes what arrives. Every step stays inside the chosen folder, also when
//! links are put in the way. A file gets its name only when it is whole.
use crate::files::{Manifest, numbered, places};
use crate::wire::Wanted;
use anyhow::{Context, Result, ensure};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, File, OpenOptions};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

pub const BLOCK: u64 = 1 << 20;
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Existing {
    #[default]
    KeepBoth,
    Skip,
    Replace,
}
pub fn blocks(size: u64) -> u32 {
    size.div_ceil(BLOCK) as u32
}
struct Open {
    file: u32,
    data: File,
    marks: File,
    /// Blocks that are written and marked.
    done: Vec<bool>,
    /// Present block, how much of it is there, and its sum so far.
    at: u32,
    filled: u64,
    sum: Sha256,
}
pub struct Store {
    dir: Dir,
    /// For people.
    pub path: PathBuf,
    parts: String,
    manifest: Manifest,
    places: Vec<Vec<String>>,
    existing: Existing,
    /// None: not wanted or not finished yet.
    saved: Vec<Option<bool>>,
    open: Option<Open>,
}
fn new_file(o: &mut OpenOptions) -> &mut OpenOptions {
    o.read(true).write(true).create(true)
}
impl Store {
    /// `skip` holds the numbers of files nobody wants.
    pub fn open(path: &Path, m: Manifest, existing: Existing, skip: &[u32]) -> Result<Self> {
        m.check()?;
        let dir =
            Dir::open_ambient_dir(path, ambient_authority()).context("Ordner nicht lesbar")?;
        let parts = folder(&m);
        dir.create_dir_all(&parts).context(WRITE)?;
        let places = places(&m);
        let mut s = Self {
            dir,
            path: path.into(),
            parts,
            saved: vec![None; places.len()],
            places,
            manifest: m,
            existing,
            open: None,
        };
        for i in skip {
            if let Some(v) = s.saved.get_mut(*i as usize) {
                *v = Some(false)
            }
        }
        for (i, e) in s.manifest.entries.iter().enumerate() {
            if e.size.is_none() && s.saved[i].is_none() {
                s.dir.create_dir_all(s.places[i].join("/")).context(WRITE)?;
                s.saved[i] = Some(true)
            }
        }
        // A completed file may have been edited after a crash. A path and
        // length alone are not proof that the original bytes survived.
        for (i, e) in s.manifest.entries.iter().enumerate() {
            if let Some(size) = e.size
                && s.saved[i].is_none()
                && s.verified(i, size)
            {
                s.saved[i] = Some(true);
            }
        }
        if existing == Existing::Skip {
            for i in 0..s.places.len() {
                let there = s.dir.symlink_metadata(s.places[i].join("/")).is_ok();
                if s.saved[i].is_none() && there {
                    s.saved[i] = Some(false)
                }
            }
        }
        Ok(s)
    }
    fn verified(&self, i: usize, size: u64) -> bool {
        let Ok(record) = self.dir.open(self.part(i as u32, "fertig")) else {
            return false;
        };
        let mut bytes = Vec::new();
        if record.take(32769).read_to_end(&mut bytes).is_err() || bytes.len() > 32768 {
            return false;
        }
        // Old receipts without a checksum are deliberately not trusted.
        let Ok((path, expected)) = serde_json::from_slice::<(String, String)>(&bytes) else {
            return false;
        };
        let Some((_, folders)) = self.places[i].split_last() else {
            return false;
        };
        if path.rsplit_once('/').map_or("", |p| p.0) != folders.join("/") {
            return false;
        }
        if !self
            .dir
            .symlink_metadata(&path)
            .is_ok_and(|m| m.is_file() && m.len() == size)
        {
            return false;
        }
        let Ok(mut f) = self.dir.open(&path) else {
            return false;
        };
        let mut digest = Sha256::new();
        std::io::copy(&mut f, &mut digest).is_ok_and(|n| n == size)
            && hex::encode(digest.finalize()) == expected
    }
    /// Publish without overwriting a file created between selection and commit.
    fn publish(
        &self,
        file: u32,
        folders: &[String],
        name: &str,
        replace: bool,
    ) -> std::io::Result<()> {
        let from = self.dir.open_dir(&self.parts)?;
        let to = if folders.is_empty() {
            self.dir.try_clone()?
        } else {
            self.dir.open_dir(folders.join("/"))?
        };
        let part = format!("{file}.teil");
        if replace {
            return from.rename(part, &to, name);
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            use rustix::fs::{RenameFlags, renameat_with};
            Ok(renameat_with(
                &from,
                part,
                &to,
                name,
                RenameFlags::NOREPLACE,
            )?)
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            from.hard_link(&part, &to, name)?;
            from.remove_file(part)
        }
    }
    pub fn skipped(&self) -> (usize, u64) {
        self.manifest
            .entries
            .iter()
            .zip(&self.saved)
            .filter_map(|(e, s)| if *s == Some(false) { e.size } else { None })
            .fold((0, 0), |(n, b), size| (n + 1, b + size))
    }
    fn part(&self, file: u32, what: &str) -> String {
        format!("{}/{file}.{what}", self.parts)
    }
    fn size(&self, file: u32) -> Result<u64> {
        let e = self.manifest.entries.get(file as usize);
        e.and_then(|e| e.size).context("Unerwartete Datei")
    }
    /// What is still missing. Reads again what lies there from an earlier try,
    /// so a damaged block is fetched anew.
    pub fn wanted(&mut self) -> Result<Vec<Wanted>> {
        self.open = None;
        let mut all = vec![];
        for (i, e) in self.manifest.entries.iter().enumerate() {
            let (Some(size), None) = (e.size, self.saved[i]) else {
                continue;
            };
            let file = i as u32;
            let done = self.intact(file, size).unwrap_or_default();
            let mut have: Vec<(u32, u32)> = vec![];
            for (b, _) in done.iter().enumerate().filter(|d| *d.1) {
                match have.last_mut() {
                    Some(l) if l.1 == b as u32 => l.1 += 1,
                    _ => have.push((b as u32, b as u32 + 1)),
                }
            }
            all.push(Wanted { file, have })
        }
        Ok(all)
    }
    fn intact(&self, file: u32, size: u64) -> Result<Vec<bool>> {
        let mut marks = vec![];
        let m = self.dir.open(self.part(file, "summen"))?;
        m.take(blocks(size) as u64 * 32).read_to_end(&mut marks)?;
        let mut data = self.dir.open(self.part(file, "teil"))?;
        let mut done = vec![false; blocks(size) as usize];
        let mut b = vec![0; BLOCK as usize];
        for (i, mark) in marks.as_chunks::<32>().0.iter().enumerate() {
            if *mark == [0; 32] {
                continue;
            }
            let start = i as u64 * BLOCK;
            let n = (size - start).min(BLOCK) as usize;
            data.seek(SeekFrom::Start(start))?;
            done[i] = data.read_exact(&mut b[..n]).is_ok() && Sha256::digest(&b[..n])[..] == *mark
        }
        Ok(done)
    }
    fn select(&mut self, file: u32) -> Result<()> {
        if self.open.as_ref().is_some_and(|o| o.file == file) {
            return Ok(());
        }
        let size = self.size(file)?;
        ensure!(self.saved[file as usize].is_none(), "Unerwartete Datei");
        let done = self
            .intact(file, size)
            .unwrap_or(vec![false; blocks(size) as usize]);
        let mut o = OpenOptions::new();
        let data = self
            .dir
            .open_with(self.part(file, "teil"), new_file(&mut o))
            .context(WRITE)?;
        let marks = self
            .dir
            .open_with(self.part(file, "summen"), new_file(&mut o))
            .context(WRITE)?;
        self.open = Some(Open {
            file,
            data,
            marks,
            done,
            at: u32::MAX,
            filled: 0,
            sum: Sha256::new(),
        });
        Ok(())
    }
    /// Blocks come whole and in order inside; which block comes is free.
    pub fn write(&mut self, file: u32, offset: u64, bytes: &[u8]) -> Result<()> {
        self.select(file)?;
        let size = self.size(file)?;
        let o = self.open.as_mut().context("Unerwartete Datei")?;
        let end = offset.checked_add(bytes.len() as u64).context(ODD)?;
        ensure!(!bytes.is_empty() && end <= size, ODD);
        let block = (offset / BLOCK) as u32;
        let inside = offset % BLOCK;
        ensure!(inside + bytes.len() as u64 <= BLOCK, ODD);
        if inside == 0 {
            (o.at, o.filled, o.sum) = (block, 0, Sha256::new());
        }
        ensure!(block == o.at && inside == o.filled, ODD);
        o.data.seek(SeekFrom::Start(offset)).context(WRITE)?;
        o.data.write_all(bytes).context(WRITE)?;
        o.sum.update(bytes);
        o.filled += bytes.len() as u64;
        if end == size || o.filled == BLOCK {
            let sum = std::mem::take(&mut o.sum).finalize();
            o.marks
                .seek(SeekFrom::Start(block as u64 * 32))
                .context(WRITE)?;
            o.marks.write_all(&sum).context(WRITE)?;
            o.done[block as usize] = true;
            o.at = u32::MAX;
        }
        Ok(())
    }
    /// Checks the whole file and gives it its name. False if it is not what the
    /// sender has: then it has to come once more.
    pub fn finish(&mut self, file: u32, sha256: &str) -> Result<bool> {
        self.select(file)?;
        let mut o = self.open.take().context("Unerwartete Datei")?;
        let size = self.size(file)?;
        let mut whole = o.done.iter().all(|d| *d);
        if whole {
            o.data.set_len(size).context(WRITE)?;
            o.data.sync_all().context(WRITE)?;
            o.data.seek(SeekFrom::Start(0))?;
            let mut sum = Sha256::new();
            std::io::copy(&mut o.data, &mut sum)?;
            whole = hex::encode(sum.finalize()) == sha256;
        }
        drop(o);
        if !whole {
            let _ = self.dir.remove_file(self.part(file, "summen"));
            return Ok(false);
        }
        let place = self.places[file as usize].clone();
        let (name, folders) = place.split_last().context("Unzulässiger Pfad")?;
        if !folders.is_empty() {
            self.dir.create_dir_all(folders.join("/")).context(WRITE)?;
        }
        let mut n = 1;
        loop {
            let name = if n == 1 {
                name.clone()
            } else {
                numbered(name, n)
            };
            let to = [folders, std::slice::from_ref(&name)].concat().join("/");
            let replace = self.existing == Existing::Replace && n == 1;
            if replace && self.dir.symlink_metadata(&to).is_ok_and(|m| m.is_dir()) {
                n += 1;
                continue;
            }
            match self.publish(file, folders, &name, replace) {
                Ok(()) => {}
                Err(e) if !replace && e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if self.existing == Existing::Skip {
                        return Err(e).context("Zieldatei wurde inzwischen angelegt.");
                    }
                    n += 1;
                    continue;
                }
                Err(e) => return Err(e).context(WRITE),
            }
            foreign(&self.path.join(&to));
            let record = serde_json::to_vec(&(&to, sha256))?;
            self.dir
                .write(self.part(file, "fertig"), record)
                .context(WRITE)?;
            break;
        }
        let _ = self.dir.remove_file(self.part(file, "summen"));
        self.saved[file as usize] = Some(true);
        Ok(true)
    }
    pub fn give_up(&mut self, file: u32) {
        self.open = None;
        if let Some(s) = self.saved.get_mut(file as usize) {
            *s = Some(false)
        }
        let _ = self.dir.remove_file(self.part(file, "teil"));
        let _ = self.dir.remove_file(self.part(file, "summen"));
    }
    /// Bytes that need not come any more, given what `wanted` said.
    pub fn there(&self, wanted: &[Wanted]) -> u64 {
        let missing = wanted.iter().map(|w| {
            let size = self.size(w.file).unwrap_or(0);
            let part = |b: u32| (size - b as u64 * BLOCK).min(BLOCK);
            size - w.have.iter().flat_map(|h| h.0..h.1).map(part).sum::<u64>()
        });
        self.manifest.total() - missing.sum::<u64>()
    }
    /// Everything has been decided about every file.
    pub fn complete(&self) -> bool {
        self.saved.iter().all(Option::is_some)
    }
    pub fn count(&self) -> usize {
        let files = self.manifest.entries.iter().zip(&self.saved);
        files
            .filter(|(e, s)| e.size.is_some() && **s == Some(true))
            .count()
    }
    /// Removes the parts. What has its name already stays.
    pub fn tidy(mut self) {
        self.open = None;
        let _ = self.dir.remove_dir_all(&self.parts);
    }
    /// The part of the first files that is a single one, to show it.
    pub fn shown(&self) -> PathBuf {
        let first = self
            .places
            .iter()
            .zip(&self.saved)
            .find(|(_, s)| **s != Some(false))
            .and_then(|(p, _)| p.first());
        first.map_or(self.path.clone(), |p| self.path.join(p))
    }
}
const WRITE: &str = "Schreiben nicht möglich";
const ODD: &str = "Unerwartete Daten";
fn folder(m: &Manifest) -> String {
    format!(".wyrmdrop-{}", m.id())
}
/// Whether an earlier try has left something to go on with.
pub fn begun(path: &Path, m: &Manifest) -> bool {
    path.join(folder(m)).is_dir()
}
/// Files that arrived whole stay.
pub fn discard(path: &Path, m: &Manifest) -> Result<()> {
    let dir = Dir::open_ambient_dir(path, ambient_authority()).context("Ordner nicht lesbar")?;
    dir.remove_dir_all(folder(m)).context(WRITE)
}
/// Tells the system that the file comes from somebody else, so that it asks
/// before running it.
fn foreign(_path: &Path) {
    #[cfg(windows)]
    {
        let mut p = _path.as_os_str().to_owned();
        p.push(":Zone.Identifier");
        let _ = std::fs::write(p, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", "com.apple.quarantine", "0081;00000000;WyrmDrop;"])
            .arg(_path)
            .status();
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::Entry;
    fn one(name: &str, size: u64) -> Manifest {
        let entry = Entry {
            path: name.split('/').map(Into::into).collect(),
            size: Some(size),
            changed: 1,
        };
        Manifest {
            entries: vec![entry],
        }
    }
    fn content(n: usize) -> Vec<u8> {
        (0..n).map(|i| (i * 7 + i / 251) as u8).collect()
    }
    fn send(s: &mut Store, w: &Wanted, all: &[u8]) -> usize {
        let mut sent = 0;
        for (b, block) in all.chunks(BLOCK as usize).enumerate() {
            if w.have.iter().any(|h| (h.0..h.1).contains(&(b as u32))) {
                continue;
            }
            for (i, c) in block.chunks(50_000).enumerate() {
                s.write(0, b as u64 * BLOCK + i as u64 * 50_000, c).unwrap();
                sent += c.len();
            }
        }
        sent
    }
    fn sum(b: &[u8]) -> String {
        hex::encode(Sha256::digest(b))
    }
    #[test]
    fn a_transfer_goes_on_and_damage_is_repaired() {
        let d = tempfile::tempdir().unwrap();
        let all = content(3 * BLOCK as usize + 500);
        let m = one("a/b.bin", all.len() as u64);
        let mut s = Store::open(d.path(), m.clone(), Existing::KeepBoth, &[]).unwrap();
        assert_eq!(s.wanted().unwrap()[0].have, []);
        let half = 2 * BLOCK as usize + 70_000;
        for (i, c) in all[..half].chunks(50_000).enumerate() {
            // Not across the edge of a block.
            let at = i * 50_000;
            let edge = (at / BLOCK as usize + 1) * BLOCK as usize;
            let cut = c.len().min(edge - at);
            if cut < c.len() {
                break;
            }
            s.write(0, at as u64, c).unwrap();
        }
        drop(s);
        let mut s = Store::open(d.path(), m.clone(), Existing::KeepBoth, &[]).unwrap();
        let w = s.wanted().unwrap();
        send(&mut s, &w[0], &all[..2 * BLOCK as usize]);
        assert!(!d.path().join("a/b.bin").exists());
        drop(s);
        // One block breaks on the disk.
        let part = d.path().join(format!(".wyrmdrop-{}/0.teil", m.id()));
        let mut b = std::fs::read(&part).unwrap();
        b[5] ^= 1;
        std::fs::write(&part, b).unwrap();
        let mut s = Store::open(d.path(), m, Existing::KeepBoth, &[]).unwrap();
        let w = s.wanted().unwrap();
        assert_eq!(w[0].have, [(1, 2)]);
        let sent = send(&mut s, &w[0], &all);
        assert_eq!(sent as u64, 2 * BLOCK + 500);
        assert!(s.finish(0, &sum(&all)).unwrap() && s.complete());
        // A whole file does not come twice, even after a new start.
        let m = s.manifest.clone();
        drop(s);
        let mut s = Store::open(d.path(), m, Existing::KeepBoth, &[]).unwrap();
        assert!(s.complete() && s.wanted().unwrap().is_empty() && s.there(&[]) == all.len() as u64);
        s.tidy();
        assert_eq!(std::fs::read(d.path().join("a/b.bin")).unwrap(), all);
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
    #[test]
    fn existing_files_are_safe() {
        let d = tempfile::tempdir().unwrap();
        let at = d.path().join("x.txt");
        std::fs::write(&at, "mine").unwrap();
        let run = |e| {
            let mut s = Store::open(d.path(), one("x.txt", 3), e, &[]).unwrap();
            for w in s.wanted().unwrap() {
                send(&mut s, &w, b"new");
                s.finish(0, &sum(b"new")).unwrap();
            }
            s.tidy()
        };
        run(Existing::Skip);
        run(Existing::KeepBoth);
        assert_eq!(std::fs::read(&at).unwrap(), b"mine");
        assert_eq!(std::fs::read(d.path().join("x (2).txt")).unwrap(), b"new");
        run(Existing::Replace);
        assert_eq!(std::fs::read(&at).unwrap(), b"new");
    }
    #[test]
    fn wrong_or_missing_content_gets_no_name() {
        let d = tempfile::tempdir().unwrap();
        let mut s = Store::open(d.path(), one("x", 3), Existing::KeepBoth, &[]).unwrap();
        assert!(!s.finish(0, &sum(b"new")).unwrap());
        s.write(0, 0, b"bad").unwrap();
        assert!(!s.finish(0, &sum(b"new")).unwrap());
        for (file, offset, b) in [
            (1, 0, &b"a"[..]),
            (0, 3, b"a"),
            (0, u64::MAX, b"a"),
            (0, 0, b"four"),
            (0, 0, b""),
            (0, 1, b"a"),
        ] {
            assert!(s.write(file, offset, b).is_err());
        }
        assert!(!d.path().join("x").exists());
        s.write(0, 0, b"new").unwrap();
        assert!(s.finish(0, &sum(b"new")).unwrap());
        // Empty files exist as well.
        let mut s = Store::open(d.path(), one("leer", 0), Existing::KeepBoth, &[]).unwrap();
        assert!(s.finish(0, &sum(b"")).unwrap() && d.path().join("leer").exists());
    }
    #[test]
    fn what_was_begun_can_be_thrown_away() {
        let d = tempfile::tempdir().unwrap();
        std::fs::write(d.path().join("meins"), "bleibt").unwrap();
        let m = one("a", 9);
        assert!(!begun(d.path(), &m) && discard(d.path(), &m).is_err());
        let mut s = Store::open(d.path(), m.clone(), Existing::KeepBoth, &[]).unwrap();
        s.wanted().unwrap();
        s.write(0, 0, b"vier").unwrap();
        drop(s);
        assert!(begun(d.path(), &m));
        discard(d.path(), &m).unwrap();
        assert!(!begun(d.path(), &m));
        assert_eq!(std::fs::read_dir(d.path()).unwrap().count(), 1);
    }
    #[test]
    fn links_lead_nowhere() {
        #[cfg(unix)]
        use std::os::unix::fs::symlink;
        #[cfg(windows)]
        use std::os::windows::fs::symlink_dir as symlink;
        let (d, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        if let Err(e) = symlink(out.path(), d.path().join("a")) {
            // Windows only lets administrators and developers do that.
            if cfg!(windows) {
                return;
            }
            panic!("{e}");
        }
        let mut s = Store::open(d.path(), one("a/x", 3), Existing::Replace, &[]).unwrap();
        s.write(0, 0, b"new").unwrap();
        assert!(s.finish(0, &sum(b"new")).is_err());
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
        // Links as the part folder itself.
        let m = one("y", 3);
        symlink(out.path(), d.path().join(format!(".wyrmdrop-{}", m.id()))).unwrap();
        let s = Store::open(d.path(), m, Existing::Replace, &[]);
        assert!(s.is_err() || s.unwrap().write(0, 0, b"new").is_err());
        assert_eq!(std::fs::read_dir(out.path()).unwrap().count(), 0);
    }
    #[test]
    fn review_changed_completed_file() {
        let d = tempfile::tempdir().unwrap();
        let mut m = one("first", 3);
        m.entries.push(one("second", 10).entries.remove(0));
        let mut s = Store::open(d.path(), m.clone(), Existing::KeepBoth, &[]).unwrap();
        let w = s.wanted().unwrap();
        send(&mut s, &w[0], b"abc");
        assert!(s.finish(0, &sum(b"abc")).unwrap());
        drop(s);
        std::fs::write(d.path().join("first"), b"xyz").unwrap();
        let mut s = Store::open(d.path(), m, Existing::KeepBoth, &[]).unwrap();
        let requested = s.wanted().unwrap();
        assert_eq!(
            requested.len(),
            2,
            "changed first file should be requested again"
        );
    }
}
