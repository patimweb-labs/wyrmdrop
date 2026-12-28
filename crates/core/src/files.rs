//! The list of what is offered. It comes from somebody else, so every name is
//! checked before anything is written.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
use unicode_normalization::UnicodeNormalization;

pub const MOST: usize = 100_000;
const DEPTH: usize = 32;
/// One petabyte. Sums stay far away from overflowing.
const SIZE: u64 = 1 << 50;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// Folders first, then the name.
    pub path: Vec<String>,
    /// None for a folder.
    pub size: Option<u64>,
    /// Milliseconds since 1970.
    pub changed: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub entries: Vec<Entry>,
}
impl Manifest {
    pub fn total(&self) -> u64 {
        self.entries.iter().filter_map(|e| e.size).sum()
    }
    pub fn files(&self) -> usize {
        self.entries.iter().filter(|e| e.size.is_some()).count()
    }
    /// The same files offered again have the same number.
    pub fn id(&self) -> String {
        let text = serde_json::to_vec(self).unwrap_or_default();
        hex::encode(&Sha256::digest(text)[..8])
    }
    pub fn check(&self) -> Result<()> {
        ensure!(!self.entries.is_empty(), "Keine Dateien");
        ensure!(self.entries.len() <= MOST, "Zu viele Dateien");
        let mut sum = 0u64;
        for e in &self.entries {
            ensure!((1..=DEPTH).contains(&e.path.len()), "Unzulässiger Pfad");
            for p in &e.path {
                let bad = |c: char| c == '/' || c == '\\' || c == '\0';
                let fine = !p.is_empty() && p != "." && p != ".." && p.len() <= 255;
                ensure!(fine && !p.contains(bad), "Unzulässiger Pfad")
            }
            sum = sum.saturating_add(e.size.unwrap_or(0));
            ensure!(sum <= SIZE, "Zu groß")
        }
        Ok(())
    }
}
/// What is offered and where it lies here.
#[derive(Clone, Default)]
pub struct Selection {
    pub manifest: Manifest,
    pub sources: Vec<PathBuf>,
    /// Links and devices, which are never followed.
    pub skipped: usize,
}
fn changed(m: &std::fs::Metadata) -> u64 {
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok());
    t.map_or(0, |t| t.as_millis() as u64)
}
pub fn unchanged(m: &std::fs::Metadata, e: &Entry) -> bool {
    m.is_file() && Some(m.len()) == e.size && changed(m) == e.changed
}
pub fn hidden(name: &str) -> bool {
    name.starts_with('.') || ["thumbs.db", "desktop.ini"].contains(&&*name.to_lowercase())
}
impl Selection {
    /// Adds a file or a whole folder.
    pub fn add(&mut self, from: &Path, with_hidden: bool) -> Result<()> {
        let top = from.file_name().context("Ohne Namen")?;
        let taken = |s: &str| self.manifest.entries.iter().any(|e| e.path[0] == s);
        let top = top.to_str().context("Unlesbarer Name")?.to_owned();
        ensure!(!taken(&top), "Ist schon dabei");
        let walk = walkdir::WalkDir::new(from).sort_by_file_name();
        let shown = |e: &walkdir::DirEntry| {
            with_hidden || e.depth() == 0 || !hidden(&e.file_name().to_string_lossy())
        };
        let mut new = vec![];
        for e in walk.into_iter().filter_entry(shown) {
            let e = e.context("Nicht lesbar")?;
            let kind = e.file_type();
            if !kind.is_dir() && !kind.is_file() {
                self.skipped += 1;
                continue;
            }
            let mut path = vec![top.clone()];
            for p in e.path().strip_prefix(from)?.components() {
                path.push(p.as_os_str().to_str().context("Unlesbarer Name")?.into())
            }
            let m = e.metadata()?;
            let entry = Entry {
                path,
                size: kind.is_file().then_some(m.len()),
                changed: if kind.is_file() { changed(&m) } else { 0 },
            };
            new.push((entry, e.into_path()));
            if self.sources.len() + new.len() > MOST {
                bail!("Zu viele Dateien")
            }
        }
        for (e, p) in new {
            self.manifest.entries.push(e);
            self.sources.push(p)
        }
        Ok(())
    }
    /// Takes away a file or folder that was added.
    pub fn remove(&mut self, top: &str) {
        let keep: Vec<_> = (self.manifest.entries.iter().map(|e| e.path[0] != top)).collect();
        let mut k = keep.iter();
        self.manifest.entries.retain(|_| *k.next().unwrap());
        let mut k = keep.iter();
        self.sources.retain(|_| *k.next().unwrap());
    }
}
/// A name every system can store. Windows is the strictest one.
pub fn tame(name: &str) -> String {
    let odd = |c: char| {
        c.is_control()
            || r#"<>:"/\|?*"#.contains(c)
            || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
    };
    let mut s: String = name.nfc().map(|c| if odd(c) { '_' } else { c }).collect();
    while s.ends_with(['.', ' ']) {
        s.pop();
    }
    let stem = s.split('.').next().unwrap_or("").trim_end().to_uppercase();
    let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&&*stem)
        || (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.chars().count() == 4;
    if s.is_empty() || device {
        s.insert(0, '_')
    }
    while s.len() > 240 {
        s.pop();
    }
    s
}
/// Same for a system that does not care about upper and lower case.
fn folded(path: &[String]) -> String {
    path.join("/").to_lowercase()
}
/// Inserts a number before the ending.
pub fn numbered(name: &str, n: usize) -> String {
    match name.rfind('.').filter(|i| *i > 0) {
        Some(i) => format!("{} ({n}){}", &name[..i], &name[i..]),
        None => format!("{name} ({n})"),
    }
}
/// Where every entry goes, below the chosen folder. No two files share a place,
/// and no file takes the place of a folder.
pub fn places(m: &Manifest) -> Vec<Vec<String>> {
    let tamed = |e: &Entry| e.path.iter().map(|p| tame(p)).collect::<Vec<_>>();
    let mut folders = HashSet::new();
    for e in &m.entries {
        let p = tamed(e);
        let end = if e.size.is_none() {
            p.len()
        } else {
            p.len() - 1
        };
        for n in 1..=end {
            folders.insert(folded(&p[..n]));
        }
    }
    let mut files = HashSet::new();
    m.entries
        .iter()
        .map(|e| {
            let mut p = tamed(e);
            if e.size.is_some() {
                let name = p.pop().unwrap_or_default();
                let mut n = 1;
                loop {
                    p.push(if n == 1 {
                        name.clone()
                    } else {
                        numbered(&name, n)
                    });
                    let f = folded(&p);
                    if !folders.contains(&f) && files.insert(f) {
                        break;
                    }
                    p.pop();
                    n += 1;
                }
            }
            p
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;
    fn m(paths: &[(&str, Option<u64>)]) -> Manifest {
        let entry = |(p, size): &(&str, Option<u64>)| Entry {
            path: p.split('/').map(Into::into).collect(),
            size: *size,
            changed: 0,
        };
        Manifest {
            entries: paths.iter().map(entry).collect(),
        }
    }
    #[test]
    fn dangerous_lists_are_refused() {
        assert!(m(&[("a/b.txt", Some(1)), ("c", None)]).check().is_ok());
        let deep = vec!["x"; 33].join("/");
        let long = "x".repeat(256);
        for p in [
            "../a",
            "a/../b",
            "/etc/passwd",
            "a//b",
            ".",
            "",
            "a\\b",
            "a\0",
            &deep,
            &long,
        ] {
            assert!(m(&[(p, Some(1))]).check().is_err(), "{p:?}");
        }
        assert!(m(&[]).check().is_err());
        assert!(
            m(&[("a", Some(u64::MAX)), ("b", Some(u64::MAX))])
                .check()
                .is_err()
        );
    }
    #[test]
    fn names_fit_every_system() {
        for (a, b) in [
            ("Größe.txt", "Größe.txt"),
            ("Gro\u{308}ße", "Größe"),
            ("a:b", "a_b"),
            ("x.exe:evil", "x.exe_evil"),
            ("con", "_con"),
            ("NUL.txt", "_NUL.txt"),
            ("com1", "_com1"),
            ("company", "company"),
            ("name. . ", "name"),
            ("...", "_"),
            ("a\u{202e}gpj.exe", "a_gpj.exe"),
        ] {
            assert_eq!(tame(a), b);
        }
        assert!(tame(&"ä".repeat(127)).len() <= 240);
    }
    #[test]
    fn nobody_shares_a_place() {
        let all = [
            ("A.txt", Some(1)),
            ("a.TXT", Some(1)),
            ("d/x", Some(1)),
            ("D", Some(1)),
            ("a:b", Some(1)),
            ("a?b", Some(1)),
        ];
        let p: Vec<_> = places(&m(&all)).iter().map(|p| p.join("/")).collect();
        assert_eq!(p, ["A.txt", "a (2).TXT", "d/x", "D (2)", "a_b", "a_b (2)"]);
    }
    #[test]
    fn random_lists_never_leave_the_folder() {
        let mut seed = 1u64;
        let mut next = |n: usize| {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n
        };
        let bits = [
            "a", "..", ".", "/", "\\", ":", "CON", " ", "ä", "\0", "\n", "C:", "~", "$",
        ];
        for _ in 0..20_000 {
            let entry = |next: &mut dyn FnMut(usize) -> usize| Entry {
                path: (0..next(4))
                    .map(|_| (0..next(4)).map(|_| bits[next(bits.len())]).collect())
                    .collect(),
                size: (next(3) > 0).then_some(1),
                changed: 0,
            };
            let m = Manifest {
                entries: (0..next(5)).map(|_| entry(&mut next)).collect(),
            };
            if m.check().is_err() {
                continue;
            }
            for p in places(&m).iter().flatten() {
                assert!(
                    !p.is_empty() && p != "." && p != ".." && !p.contains(['/', '\\', ':', '\0']),
                    "{p:?}"
                );
            }
        }
    }
    #[test]
    fn a_folder_is_read_without_following_links() {
        let d = tempfile::tempdir().unwrap();
        let top = d.path().join("Fotos");
        std::fs::create_dir_all(top.join("leer")).unwrap();
        std::fs::write(top.join("a.txt"), "abc").unwrap();
        std::fs::write(top.join(".geheim"), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc", top.join("etc")).unwrap();
        let mut s = Selection::default();
        s.add(&top, false).unwrap();
        let names: Vec<_> = s
            .manifest
            .entries
            .iter()
            .map(|e| e.path.join("/"))
            .collect();
        assert_eq!(names, ["Fotos", "Fotos/a.txt", "Fotos/leer"]);
        assert_eq!(s.skipped, cfg!(unix) as usize);
        assert!(s.add(&top, false).is_err());
        let id = s.manifest.id();
        s.remove("Fotos");
        assert!(s.sources.is_empty());
        s.add(&top, true).unwrap();
        assert!(s.manifest.files() == 2 && s.manifest.id() != id);
    }
}
